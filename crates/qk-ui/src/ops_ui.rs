//! Operations progress strip and the conflict dialog.

use egui::{Align2, CornerRadius, Rect, Ui, Vec2, Window, pos2, vec2};

use qk_core::{Conflict, format_relative, format_size};

use crate::deco;
use crate::icons::{Icon, paint};
use crate::preview_cache::PreviewCache;
use crate::theme::Palette;

#[derive(Clone, Debug)]
pub struct ProgressView {
    /// "Copying 3 items to Backup".
    pub title: String,
    /// "Copying 3 items", for the status bar.
    pub short: String,
    pub icon: Icon,
    /// 0..=1 for the whole batch.
    pub fraction: f32,
    /// Under the bar: what is being copied, or why the row waits.
    pub current: String,
    pub started: std::time::Instant,
    /// Waiting for the operations before it.
    pub queued: bool,
}

impl ProgressView {
    pub fn new(title: String, short: String, icon: Icon) -> Self {
        Self {
            title,
            short,
            icon,
            fraction: 0.0,
            current: String::new(),
            started: std::time::Instant::now(),
            queued: true,
        }
    }

    /// "2 s restantes", once there is enough progress to extrapolate.
    pub fn remaining(&self) -> Option<String> {
        if !self.fraction.is_finite() || self.fraction < 0.03 || self.fraction >= 1.0 {
            return None;
        }
        let elapsed = self.started.elapsed().as_secs_f32();
        let left = (elapsed / self.fraction * (1.0 - self.fraction)).ceil() as u64;
        Some(match left {
            0..=59 => trf!("{left} s left", "{left} s restantes"),
            60..=3599 => trf!("{} min left", "{} min restantes", left.div_ceil(60)),
            _ => trf!("{} h left", "{} h restantes", left / 3600),
        })
    }
}

/// The floating panel at the bottom right while operations run or wait, one
/// row each. Returns the row whose close button was clicked.
pub fn ops_panel(
    ctx: &egui::Context,
    palette: &Palette,
    rows: &[ProgressView],
    bottom_right: egui::Pos2,
) -> Option<usize> {
    let mut closed = None;
    let row_h = palette.m.op_row_h;
    let size = vec2(palette.m.op_panel_w, row_h * rows.len() as f32);
    let rect = Rect::from_min_size(bottom_right - size, size);
    let radius = CornerRadius::same(palette.m.panel_radius);
    egui::Area::new(egui::Id::unique("quack-ops-panel")).order(egui::Order::Foreground).fixed_pos(rect.min).show(
        ctx,
        |ui| {
            let painter = ui.painter();
            painter.add(deco::float_shadow(palette, 12, 32).as_shape(rect, radius));
            painter.rect_filled(rect, radius, palette.floating);
            painter.rect_stroke(
                rect,
                radius,
                egui::Stroke::new(palette.hairline(), palette.separator_strong),
                egui::StrokeKind::Inside,
            );
            for (index, view) in rows.iter().enumerate() {
                let row = Rect::from_min_size(pos2(rect.left(), rect.top() + index as f32 * row_h), vec2(size.x, row_h));
                if index > 0 {
                    deco::rule(painter, row.left_top(), row.right_top(), palette.separator, palette);
                }
                if op_row(ui, palette, row, view, index) {
                    closed = Some(index);
                }
            }
        },
    );
    closed
}

/// One operation: icon, title and close; the bar; what it is doing and how
/// long it has left, or "Queued".
fn op_row(ui: &Ui, palette: &Palette, row: Rect, view: &ProgressView, index: usize) -> bool {
    let painter = ui.painter();
    let inner = row.shrink2(vec2(18.0, 0.0));
    let head = Rect::from_min_size(pos2(inner.left(), row.top() + 20.0), vec2(inner.width(), 24.0));
    paint(
        painter,
        Rect::from_center_size(pos2(head.left() + 7.0, head.center().y), Vec2::splat(14.0)),
        view.icon,
        palette.text_secondary,
    );
    let close = Rect::from_center_size(pos2(head.right() - 8.0, head.center().y), Vec2::splat(22.0));
    let title = Rect::from_min_max(pos2(head.left() + 26.0, head.top()), pos2(close.left() - 8.0, head.bottom()));
    deco::label_in(ui, title, &view.title, palette.medium_font(13.0), palette.text);
    let response = ui.interact(close, egui::Id::unique(("quack-op-cancel", index)), egui::Sense::click());
    if response.hovered() {
        painter.rect_filled(close, CornerRadius::same(6), palette.raised);
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    paint(painter, Rect::from_center_size(close.center(), Vec2::splat(12.0)), Icon::Close, palette.text_tertiary);

    let track = Rect::from_min_size(pos2(inner.left(), head.bottom() + 10.0), vec2(inner.width(), 2.0));
    painter.rect_filled(track, CornerRadius::same(1), palette.raised);
    if !view.queued {
        let frac = if view.fraction.is_finite() { view.fraction.clamp(0.0, 1.0) } else { 0.0 };
        let done = Rect::from_min_max(
            track.min,
            pos2(track.left() + track.width() * frac, track.bottom()),
        );
        painter.rect_filled(done, CornerRadius::same(1), palette.text);
    }

    let meta = Rect::from_min_size(pos2(inner.left(), track.bottom() + 8.0), vec2(inner.width(), 20.0));
    let right = if view.queued { tr!("Queued", "Na fila").to_string() } else { view.remaining().unwrap_or_default() };
    let drawn = deco::label_right(ui, meta, &right, palette.text_font(11.5), palette.text_tertiary);
    let left = Rect::from_min_max(meta.min, pos2(drawn.left() - 12.0, meta.bottom()));
    deco::label_in(ui, left, &view.current, palette.text_font(11.5), palette.text_tertiary);
    response.clicked()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastAction {
    Undo,
    Close,
}

/// What just happened, at the bottom of the window, with Undo when it can
/// be undone. Centered on `bottom_center`.
pub fn toast(
    ctx: &egui::Context,
    palette: &Palette,
    icon: Option<Icon>,
    text: &str,
    undo: bool,
    bottom_center: egui::Pos2,
) -> Option<ToastAction> {
    let mut action = None;
    let font = palette.medium_font(13.0);
    let width_of = |words: &str| ctx.fonts_mut(|f| f.layout_no_wrap(words.to_string(), font.clone(), palette.text).size().x);
    let text_w = width_of(text);
    // Icon, "Undo", the key cap and their gaps.
    let undo_w = if undo { 30.0 + width_of(tr!("Undo", "Desfazer")) + 12.0 + 44.0 + 8.0 } else { 0.0 };
    let icon_w = if icon.is_some() { 24.0 } else { 0.0 };
    let max_w = (ctx.content_rect().width() - 32.0).max(160.0);
    // Keep the width formula in sync with `label_max_r` so short toasts never ellipsize.
    let trailing_w = if undo { undo_w + 12.0 } else { 0.0 } + 46.0;
    let raw_w = 20.0 + icon_w + text_w + 8.0 + trailing_w;
    let width = raw_w.min(max_w);
    let size = vec2(width, palette.m.toast_h);
    let rect = Rect::from_min_size(bottom_center - vec2(size.x * 0.5, size.y), size);
    let radius = CornerRadius::same(palette.m.panel_radius);
    let fg = palette.primary_text;
    let fg_dim = palette.primary_text.gamma_multiply(0.72);
    let hover_bg = palette.primary_text.gamma_multiply(0.14);
    egui::Area::new(egui::Id::unique("quack-toast")).order(egui::Order::Foreground).fixed_pos(rect.min).show(
        ctx,
        |ui| {
            let painter = ui.painter();
            painter.add(deco::float_shadow(palette, 8, 24).as_shape(rect, radius));
            painter.rect_filled(rect, radius, palette.primary_fill);
            if let Some(icon) = icon {
                let at = Rect::from_center_size(pos2(rect.left() + 27.0, rect.center().y), Vec2::splat(15.0));
                paint(painter, at, icon, fg);
            }
            let close = Rect::from_center_size(pos2(rect.right() - 25.0, rect.center().y), Vec2::splat(22.0));
            let label_max_r = (rect.right() - trailing_w).max(rect.left() + 20.0 + icon_w + 1.0);
            let label = Rect::from_min_size(
                pos2(rect.left() + 20.0 + icon_w, rect.top()),
                vec2((text_w + 4.0).min(label_max_r - (rect.left() + 20.0 + icon_w)).max(1.0), rect.height()),
            );
            deco::label_in(ui, label, text, font.clone(), fg);

            if undo {
                let button = Rect::from_min_max(
                    pos2(label.right() + 12.0, rect.top() + 8.0),
                    pos2((close.left() - 10.0).max(label.right() + 13.0), rect.bottom() - 8.0),
                );
                let response = ui.interact(button, egui::Id::unique("quack-toast-undo"), egui::Sense::click());
                response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tr!("Undo", "Desfazer")));
                if response.hovered() {
                    painter.rect_filled(button, CornerRadius::same(6), hover_bg);
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                paint(
                    painter,
                    Rect::from_center_size(pos2(button.left() + 15.0, button.center().y), Vec2::splat(13.0)),
                    Icon::Restore,
                    fg,
                );
                let words = Rect::from_min_max(pos2(button.left() + 30.0, button.top()), button.max);
                deco::label_in(ui, words, tr!("Undo", "Desfazer"), font.clone(), fg);
                deco::keycap(ui, palette, pos2(button.right() - 2.0, button.center().y), "Ctrl Z", fg);
                if response.clicked() {
                    action = Some(ToastAction::Undo);
                }
            }
            let response = ui.interact(close, egui::Id::unique("quack-toast-close"), egui::Sense::click());
            response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tr!("Dismiss", "Fechar aviso")));
            if response.hovered() {
                painter.rect_filled(close, CornerRadius::same(6), hover_bg);
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            paint(painter, Rect::from_center_size(close.center(), Vec2::splat(12.0)), Icon::Close, fg_dim);
            if response.clicked() {
                action = Some(ToastAction::Close);
            }
        },
    );
    action
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictDecision {
    Replace,
    Merge,
    KeepBoth,
    Skip,
    Cancel,
}

pub struct ConflictDialogView {
    pub conflicts: Vec<Conflict>,
    /// "Copying", "Moving": the label over the incoming item.
    pub verb: String,
    /// The conflict on screen; earlier ones are already in `decided`.
    pub current: usize,
    /// "Do the same for the other N": one answer for every remaining conflict.
    pub apply_all: bool,
    pub decided: Vec<ConflictDecision>,
}

impl ConflictDialogView {
    pub fn new(conflicts: Vec<Conflict>, verb: impl Into<String>) -> Self {
        Self { conflicts, verb: verb.into(), current: 0, apply_all: true, decided: Vec::new() }
    }

    pub fn shown(&self) -> Option<&Conflict> {
        self.conflicts.get(self.current)
    }

    /// Records the answer for the conflict on screen. True once every
    /// conflict has one; otherwise the dialog moves to the next.
    pub fn answer(&mut self, decision: ConflictDecision) -> bool {
        if self.conflicts.is_empty() {
            return true;
        }
        let remaining = self.conflicts.len().saturating_sub(self.decided.len());
        let count = if self.apply_all { remaining } else { 1 };
        self.decided.extend(std::iter::repeat_n(decision, count));
        self.current = self.decided.len();
        self.decided.len() >= self.conflicts.len()
    }
}

const CARD_H: f32 = 262.0;

/// One conflict side by side with what is already there; the answer covers
/// the rest too while "Do the same" stays checked.
pub fn conflict_dialog(
    ctx: &egui::Context,
    palette: &Palette,
    view: &mut ConflictDialogView,
    cache: &mut PreviewCache,
) -> Option<ConflictDecision> {
    let mut decision = None;
    let Some(first) = view.shown().cloned() else { return Some(ConflictDecision::Cancel) };

    // Read keys before drawing: calling into the context inside `input` deadlocks.
    let (escape, enter) = deco::modal_keys(ctx, "conflito");
    if escape {
        return Some(ConflictDecision::Cancel);
    }
    let both_dirs = first.source_is_dir && first.target_is_dir;
    if enter {
        return Some(if both_dirs { ConflictDecision::Merge } else { ConflictDecision::Replace });
    }

    deco::modal_scrim(ctx, palette, egui::Id::unique("quack-conflict-scrim"));

    Window::new("conflito")
        .order(egui::Order::Foreground)
        .title_bar(false)
        .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
        .collapsible(false)
        .resizable(false)
        .fixed_size(vec2(palette.m.dialog_w, 0.0))
        .frame(deco::panel_frame(palette))
        .show(ctx, |ui| {
            let width = palette.m.dialog_w - 52.0;
            ui.set_width(width);
            ui.spacing_mut().item_spacing = Vec2::ZERO;

            // What is already there: a copy keeps the source's name, a conversion does not.
            let name = first.target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let place = first
                .target
                .parent()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "/".to_string());
            let (title_rect, _) = ui.allocate_exact_size(vec2(width, 26.0), egui::Sense::hover());
            deco::label_in(ui, title_rect, &trf!("“{name}” already exists in {place}", "“{name}” já existe em {place}"), palette.medium_font(17.0), palette.text);
            let others = view.conflicts.len().saturating_sub(view.current + 1);
            let detail = tr!("Choose which one to keep.", "Escolha qual fica.");
            let (detail_rect, _) = ui.allocate_exact_size(vec2(width, 26.0), egui::Sense::hover());
            deco::label_in(ui, detail_rect, detail, palette.text_font(13.0), palette.text_tertiary);
            ui.add_space(14.0);

            let (cards, _) = ui.allocate_exact_size(vec2(width, CARD_H), egui::Sense::hover());
            let card_w = (width - 14.0) / 2.0;
            let older = Rect::from_min_size(cards.min, vec2(card_w, CARD_H));
            let newer = Rect::from_min_size(pos2(cards.left() + card_w + 14.0, cards.top()), vec2(card_w, CARD_H));
            let incoming_newer = match (first.source_mtime, first.target_mtime) {
                (Some(a), Some(b)) => Some(a > b),
                _ => None,
            };
            let target = Side {
                label: tr!("At the destination", "No destino"),
                path: &first.target,
                is_dir: first.target_is_dir,
                size: first.target_size,
                mtime: first.target_mtime,
                newest: incoming_newer == Some(false),
                incoming: false,
            };
            conflict_card(ui, palette, cache, older, &target);
            let source = Side {
                label: &view.verb,
                path: &first.source,
                is_dir: first.source_is_dir,
                size: first.source_size,
                mtime: first.source_mtime,
                newest: incoming_newer == Some(true),
                incoming: true,
            };
            conflict_card(ui, palette, cache, newer, &source);

            ui.add_space(20.0);
            if others > 0 && both_dirs {
                let (check_row, _) = ui.allocate_exact_size(vec2(width, 24.0), egui::Sense::hover());
                let label = trf!("Do the same for the other {others}", "Fazer o mesmo nos outros {others}");
                if checkbox(ui, palette, check_row, view.apply_all, &label) {
                    view.apply_all = !view.apply_all;
                }
                ui.add_space(10.0);
            }
            let (footer, _) = ui.allocate_exact_size(vec2(width, 34.0), egui::Sense::hover());
            if others > 0 && !both_dirs {
                let label = trf!("Do the same for the other {others}", "Fazer o mesmo nos outros {others}");
                if checkbox(ui, palette, footer, view.apply_all, &label) {
                    view.apply_all = !view.apply_all;
                }
            }
            let mut right = footer.right();
            let buttons: &[(&str, bool, ConflictDecision)] = if both_dirs {
                &[
                    (tr!("Merge", "Mesclar"), true, ConflictDecision::Merge),
                    (tr!("Replace", "Substituir"), false, ConflictDecision::Replace),
                    (tr!("Keep both", "Manter os dois"), false, ConflictDecision::KeepBoth),
                    (tr!("Skip", "Pular"), false, ConflictDecision::Skip),
                ]
            } else {
                &[
                    (tr!("Replace", "Substituir"), true, ConflictDecision::Replace),
                    (tr!("Keep both", "Manter os dois"), false, ConflictDecision::KeepBoth),
                    (tr!("Skip", "Pular"), false, ConflictDecision::Skip),
                ]
            };
            for &(label, primary, choice) in buttons {
                let text_w = deco::line(ui, label, palette.medium_font(13.0), palette.text, 200.0).size().x;
                let rect = Rect::from_min_max(pos2(right - text_w - 30.0, footer.top()), pos2(right, footer.bottom()));
                if deco::wide_button(ui, palette, rect, label, label, "", primary).clicked() {
                    decision = Some(choice);
                }
                right = rect.left() - 8.0;
            }
        });

    decision
}

struct Side<'a> {
    label: &'a str,
    path: &'a std::path::Path,
    is_dir: bool,
    size: u64,
    mtime: Option<std::time::SystemTime>,
    newest: bool,
    incoming: bool,
}

fn conflict_card(ui: &Ui, palette: &Palette, cache: &mut PreviewCache, rect: Rect, side: &Side) {
    let painter = ui.painter();
    let radius = CornerRadius::same(10);
    if side.incoming {
        painter.rect_filled(rect, radius, palette.content);
    }
    painter.rect_stroke(rect, radius, egui::Stroke::new(palette.hairline(), palette.separator_strong), egui::StrokeKind::Inside);
    let inner = rect.shrink2(vec2(14.0, 0.0));

    let head = Rect::from_min_size(pos2(inner.left(), rect.top() + 10.0), vec2(inner.width(), 24.0));
    deco::label_in(ui, head, side.label, palette.text_font(12.0), palette.text_tertiary);
    if side.newest {
        deco::label_right(ui, head, tr!("Newer", "Mais novo"), palette.medium_font(12.0), palette.text);
    }

    let art = Rect::from_min_size(pos2(inner.left(), head.bottom() + 8.0), vec2(inner.width(), 140.0));
    let big = Rect::from_center_size(art.center(), Vec2::splat(112.0));
    if side.is_dir {
        crate::art::paint(painter, big, crate::art::Art::Folder(crate::art::Folder::Plain));
    } else if let Some(texture) = cache.texture_for(ui.ctx(), side.path, 0, art.width().max(art.height()) * palette.ppp) {
        let image = crate::preview_cache::fit_rect(&texture, art, palette.ppp);
        painter.image(texture.id(), image, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), egui::Color32::WHITE);
    } else {
        let entry = qk_core::Entry::new(
            side.path.file_name().map(|n| n.to_os_string()).unwrap_or_default(),
            side.path.to_path_buf(),
            qk_core::EntryKind::File,
        );
        crate::art::paint_entry(painter, big, &entry);
    }

    let mut y = art.bottom() + 12.0;
    let size = if side.is_dir { tr!("Folder", "Pasta").to_string() } else { format_size(side.size) };
    let modified = side.mtime.map(format_relative).unwrap_or_else(|| "—".to_string());
    for (label, value) in [(tr!("Size", "Tamanho"), size), (tr!("Modified", "Modificado"), modified)] {
        let row = Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width(), 28.0));
        deco::label_in(ui, row, label, palette.text_font(13.0), palette.text_secondary);
        deco::label_right(ui, row, &value, palette.text_font(13.0), palette.text);
        y += 28.0;
    }
}

/// A 15 px box and its label; returns true when clicked.
fn checkbox(ui: &Ui, palette: &Palette, row: Rect, on: bool, label: &str) -> bool {
    let font = palette.text_font(13.0);
    let text_w = deco::line(ui, label, font.clone(), palette.text, 300.0).size().x;
    let hit = Rect::from_min_size(row.min, vec2(15.0 + 9.0 + text_w, row.height()));
    let response = ui.interact(hit, egui::Id::unique("quack-conflict-same"), egui::Sense::click());
    let boxed = Rect::from_center_size(pos2(row.left() + 7.5, row.center().y), Vec2::splat(15.0));
    let painter = ui.painter();
    if on {
        painter.rect_filled(boxed, CornerRadius::same(4), palette.text);
        paint(painter, boxed.shrink(2.0), Icon::Check, palette.content);
    } else {
        painter.rect_stroke(boxed, CornerRadius::same(4), egui::Stroke::new(palette.hairline(), palette.text_tertiary), egui::StrokeKind::Inside);
    }
    let text = Rect::from_min_max(pos2(boxed.right() + 9.0, row.top()), pos2(hit.right(), row.bottom()));
    deco::label_in(ui, text, label, font, palette.text_secondary);
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response.clicked()
}

/// A name asked for in a dialog, starting with `text` all selected. Enter
/// or the action's button answers true, Escape or Cancel false; the
/// field keeps the keyboard meanwhile. `fresh` is true until the first draw.
/// Enter presses a dialog's main button, except on the frame it appears: the
/// key that opened it, or one meant for the list, never answers it. The key
/// is taken, so nothing behind the dialog sees it once it closes.
pub fn name_dialog(
    ctx: &egui::Context,
    palette: &Palette,
    title: &str,
    action: &str,
    text: &mut String,
    fresh: &mut bool,
) -> Option<bool> {
    let (escape, enter) = deco::modal_keys(ctx, "nome");
    if escape {
        return Some(false);
    }
    let mut answer = None;
    deco::modal_scrim(ctx, palette, egui::Id::unique("quack-name-scrim"));

    let dialog_w = palette.m.dialog_w * 0.72;
    Window::new("nome")
        .order(egui::Order::Foreground)
        .title_bar(false)
        .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
        .collapsible(false)
        .resizable(false)
        .fixed_size(vec2(dialog_w, 0.0))
        .frame(deco::panel_frame(palette))
        .show(ctx, |ui| {
            let width = dialog_w - 52.0;
            ui.set_width(width);
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let (title_rect, _) = ui.allocate_exact_size(vec2(width, 26.0), egui::Sense::hover());
            deco::label_in(ui, title_rect, title, palette.medium_font(17.0), palette.text);
            ui.add_space(12.0);
            let (field, _) = ui.allocate_exact_size(vec2(width, palette.m.path_box_h), egui::Sense::hover());
            let radius = CornerRadius::same(palette.m.item_radius);
            ui.painter().rect_filled(field, radius, palette.content);
            ui.painter().rect_stroke(field, radius, egui::Stroke::new(1.5, palette.text), egui::StrokeKind::Outside);
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(field.shrink2(vec2(8.0, 0.0))));
            let response = child.add(
                egui::TextEdit::singleline(text)
                    .frame(egui::Frame::NONE)
                    .font(palette.text_font(13.0))
                    .text_color(palette.text)
                    .align(Align2([egui::Align::Min, egui::Align::Center]))
                    .desired_width(field.width() - 16.0)
                    .min_size(vec2(0.0, field.height())),
            );
            if *fresh {
                *fresh = false;
                if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), response.id) {
                    let all = text.chars().count();
                    state.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                        egui::text::CCursor::new(0),
                        egui::text::CCursor::new(all),
                    )));
                    egui::TextEdit::store_state(ui.ctx(), response.id, state);
                }
                response.request_focus();
            }
            ui.add_space(22.0);
            let (footer, _) = ui.allocate_exact_size(vec2(width, 34.0), egui::Sense::hover());
            let mut right = footer.right();
            let ready = !text.trim().is_empty();
            for (label, primary, choice) in [(action, true, true), (tr!("Cancel", "Cancelar"), false, false)] {
                let text_w = deco::line(ui, label, palette.medium_font(13.0), palette.text, 200.0).size().x;
                let rect = Rect::from_min_max(pos2(right - text_w - 30.0, footer.top()), pos2(right, footer.bottom()));
                if deco::wide_button(ui, palette, rect, label, label, "", primary).clicked() && (ready || !choice) {
                    answer = Some(choice);
                }
                right = rect.left() - 8.0;
            }
            if enter && ready && answer.is_none() {
                answer = Some(true);
            }
        });
    answer
}

/// Asks before something that cannot be undone. `Some(true)` confirms
/// (Enter or the button), `Some(false)` gives up (Escape or Cancel).
pub fn confirm_dialog(ctx: &egui::Context, palette: &Palette, title: &str, action: &str) -> Option<bool> {
    let (escape, enter) = deco::modal_keys(ctx, "confirmar");
    if escape {
        return Some(false);
    }
    if enter {
        return Some(true);
    }
    let mut answer = None;
    deco::modal_scrim(ctx, palette, egui::Id::unique("quack-confirm-scrim"));

    let dialog_w = palette.m.dialog_w * 0.72;
    Window::new("confirmar")
        .order(egui::Order::Foreground)
        .title_bar(false)
        .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
        .collapsible(false)
        .resizable(false)
        .fixed_size(vec2(dialog_w, 0.0))
        .frame(deco::panel_frame(palette))
        .show(ctx, |ui| {
            let width = dialog_w - 52.0;
            ui.set_width(width);
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let (title_rect, _) = ui.allocate_exact_size(vec2(width, 26.0), egui::Sense::hover());
            deco::label_in(ui, title_rect, title, palette.medium_font(17.0), palette.text);
            let (detail_rect, _) = ui.allocate_exact_size(vec2(width, 26.0), egui::Sense::hover());
            deco::label_in(ui, detail_rect, tr!("This can't be undone.", "Não dá para desfazer."), palette.text_font(13.0), palette.text_tertiary);
            ui.add_space(22.0);
            let (footer, _) = ui.allocate_exact_size(vec2(width, 34.0), egui::Sense::hover());
            let mut right = footer.right();
            for (label, primary, choice) in [(action, true, true), (tr!("Cancel", "Cancelar"), false, false)] {
                let text_w = deco::line(ui, label, palette.medium_font(13.0), palette.text, 200.0).size().x;
                let rect = Rect::from_min_max(pos2(right - text_w - 30.0, footer.top()), pos2(right, footer.bottom()));
                if deco::wide_button(ui, palette, rect, label, label, "", primary).clicked() {
                    answer = Some(choice);
                }
                right = rect.left() - 8.0;
            }
        });
    answer
}

/// The code a phone reads to get `entry`. `true` when it is over.
pub fn phone_dialog(
    ctx: &egui::Context,
    palette: &Palette,
    thumbs: &mut crate::thumbs::ThumbCache,
    code: &qk_core::phone::QrCode,
    entry: &qk_core::Entry,
    sent: bool,
) -> bool {
    const CARD: f32 = 234.0;
    // What is not the code grows with the text.
    let k = palette.text_scale.max(1.0);
    let size = vec2(332.0 * k, CARD + 138.0 * k);
    let below = CARD + 36.0 * k;
    let (escape, enter) = deco::modal_keys(ctx, "phone");
    let mut over = escape || (enter && sent);
    deco::modal_scrim(ctx, palette, egui::Id::unique("quack-phone-scrim"));
    Window::new("phone")
        .order(egui::Order::Foreground)
        .title_bar(false)
        .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
        .collapsible(false)
        .resizable(false)
        .fixed_size(size)
        .frame(deco::panel_frame(palette).inner_margin(24))
        .show(ctx, |ui| {
            let (area, _) = ui.allocate_exact_size(size, egui::Sense::hover());
            let row = |y: f32, height: f32| Rect::from_center_size(pos2(area.center().x, area.top() + y), vec2(size.x, height * k));
            deco::label_in(ui, row(7.0 * k, 24.0), tr!("Send to phone", "Enviar para o celular"), palette.medium_font(16.0), palette.text);
            qr_code(ui, Rect::from_center_size(row(below - CARD * 0.5, 0.0).center(), Vec2::splat(CARD)), code);
            let hint = if sent { tr!("Sent", "Enviado") } else { tr!("Point the phone's camera, on the same network.", "Aponte a câmera do celular na mesma rede.") };
            deco::label_center(ui, row(below + 29.0 * k, 20.0), hint, palette.text_font(12.5), if sent { palette.text } else { palette.text_secondary });
            ui.painter().hline(area.x_range(), area.top() + below + 52.0 * k, (palette.m.rule, palette.separator));

            let label = if sent { tr!("Done", "Concluir") } else { tr!("Cancel", "Cancelar") };
            let text_w = deco::line(ui, label, palette.medium_font(13.0), palette.text, 200.0).size().x;
            let foot = Rect::from_min_size(pos2(area.left(), area.top() + below + 70.0 * k), vec2(size.x, 30.0 * k));
            let button = foot.with_min_x(foot.right() - text_w - 30.0);
            over |= deco::wide_button(ui, palette, button, "phone-over", label, "", sent).clicked();

            let art = Rect::from_center_size(pos2(foot.left() + 12.0, foot.center().y), vec2(24.0, 30.0));
            if !crate::thumbs::paint(ui, palette, thumbs, entry, art, true) {
                crate::art::paint_entry(ui.painter(), Rect::from_center_size(art.center(), Vec2::splat(24.0)), entry);
            }
            let line = |y: f32| Rect::from_min_max(pos2(art.right() + 10.0, foot.top() + (y - 9.0) * k), pos2(button.left() - 12.0, foot.top() + (y + 9.0) * k));
            deco::label_in(ui, line(8.0), &entry.name.to_string_lossy(), palette.text_font(12.5), palette.text);
            deco::label_in(ui, line(24.0), &format_size(entry.size.unwrap_or_default()), palette.text_font(11.0), palette.text_tertiary);
        });
    over
}

/// Dark on light in both themes, as cameras read it, with every module in whole pixels.
fn qr_code(ui: &Ui, card: Rect, code: &qk_core::phone::QrCode) {
    ui.interact(card, ui.scope_id().with("qr"), egui::Sense::hover())
        .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, "QR code"));
    let painter = ui.painter();
    painter.rect_filled(card, CornerRadius::same(12), egui::Color32::from_rgb(0xf4, 0xf3, 0xef));
    let pixel = ui.ctx().pixels_per_point();
    let module = (210.0 * pixel / code.size() as f32).floor().max(1.0) / pixel;
    let side = module * code.size() as f32;
    let corner = ((card.center() - Vec2::splat(side * 0.5)) * pixel).round() / pixel;
    let mut mesh = egui::Mesh::default();
    for y in 0..code.size() {
        for x in (0..code.size()).filter(|&x| code.get_module(x, y)) {
            let at = corner + vec2(x as f32, y as f32) * module;
            mesh.add_colored_rect(Rect::from_min_size(at, Vec2::splat(module)), egui::Color32::from_rgb(0x12, 0x12, 0x12));
        }
    }
    painter.add(mesh);
}

/// Format, level and optional password dialog for `Compress as…`.
#[allow(clippy::too_many_arguments)]
pub fn compress_dialog(
    ctx: &egui::Context,
    palette: &Palette,
    name: &mut String,
    format: &mut qk_core::ops::ArchiveFormat,
    level: &mut u8,
    password: &mut String,
    fresh: &mut bool,
) -> Option<bool> {
    let (escape, enter) = deco::modal_keys(ctx, "compactar-como");
    if escape {
        deco::wipe_secret_field(password);
        ctx.data_mut(|d| d.remove::<egui::text_edit::TextEditState>(egui::Id::unique("quack-compress-pw")));
        return Some(false);
    }
    let mut answer = None;
    deco::modal_scrim(ctx, palette, egui::Id::unique("quack-compress-scrim"));

    let dialog_w = palette.m.dialog_w * 0.92;
    Window::new("compactar-como")
        .order(egui::Order::Foreground)
        .title_bar(false)
        .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
        .collapsible(false)
        .resizable(false)
        .fixed_size(vec2(dialog_w, 0.0))
        .frame(deco::panel_frame(palette))
        .show(ctx, |ui| {
            let width = dialog_w - 52.0;
            ui.set_width(width);
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let (title_rect, _) = ui.allocate_exact_size(vec2(width, 28.0), egui::Sense::hover());
            deco::label_in(ui, title_rect, tr!("Compress as", "Compactar como"), palette.medium_font(17.0), palette.text);
            ui.add_space(14.0);

            let (name_lbl, _) = ui.allocate_exact_size(vec2(width, 18.0), egui::Sense::hover());
            deco::label_in(ui, name_lbl, tr!("Name", "Nome"), palette.text_font(12.0), palette.text_tertiary);
            ui.add_space(4.0);
            let edit = egui::TextEdit::singleline(name)
                .id(egui::Id::unique("quack-compress-name"))
                .desired_width(width)
                .margin(egui::Margin::symmetric(10, 7))
                .show(ui);
            if *fresh {
                edit.response.request_focus();
                *fresh = false;
            }
            ui.add_space(14.0);

            let (fmt_lbl, _) = ui.allocate_exact_size(vec2(width, 18.0), egui::Sense::hover());
            deco::label_in(ui, fmt_lbl, tr!("Format", "Formato"), palette.text_font(12.0), palette.text_tertiary);
            ui.add_space(6.0);
            let formats = qk_core::ops::ArchiveFormat::ALL;
            let labels: Vec<&str> = formats.iter().map(|f| f.label()).collect();
            let cur_fmt = formats.iter().position(|f| f == format).unwrap_or(0);
            let (fmt_row, _) = ui.allocate_exact_size(vec2(width, 30.0), egui::Sense::hover());
            if let Some(picked) = deco::segmented(ui, palette, fmt_row.min, "quack-compress-fmt", &labels, cur_fmt) {
                let old_ext = format.extension();
                *format = formats[picked];
                let new_ext = format.extension();
                if let Some(stem) = name.strip_suffix(old_ext) {
                    *name = format!("{stem}{new_ext}");
                }
            }
            ui.add_space(14.0);

            let (lvl_lbl, _) = ui.allocate_exact_size(vec2(width, 18.0), egui::Sense::hover());
            deco::label_in(ui, lvl_lbl, tr!("Level", "Nível"), palette.text_font(12.0), palette.text_tertiary);
            ui.add_space(6.0);
            let lvl_at = match *level {
                0..=3 => 0,
                4..=7 => 1,
                _ => 2,
            };
            let (lvl_row, _) = ui.allocate_exact_size(vec2(width, 30.0), egui::Sense::hover());
            if let Some(picked) = deco::segmented(ui, palette, lvl_row.min, "quack-compress-lvl", &[tr!("Fast", "Rápido"), tr!("Normal", "Padrão"), tr!("Maximum", "Máximo")], lvl_at) {
                *level = match picked {
                    0 => 1,
                    1 => 6,
                    _ => 9,
                };
            }

            if format.supports_password() {
                ui.add_space(14.0);
                let (pw_lbl, _) = ui.allocate_exact_size(vec2(width, 18.0), egui::Sense::hover());
                deco::label_in(ui, pw_lbl, tr!("Password (optional)", "Senha (opcional)"), palette.text_font(12.0), palette.text_tertiary);
                ui.add_space(4.0);
                egui::TextEdit::singleline(password)
                    .id(egui::Id::unique("quack-compress-pw"))
                    .password(true)
                    .desired_width(width)
                    .margin(egui::Margin::symmetric(10, 7))
                    .show(ui);
            }

            ui.add_space(22.0);
            let ready = !name.trim().is_empty();
            let (footer, _) = ui.allocate_exact_size(vec2(width, 34.0), egui::Sense::hover());
            let mut right = footer.right();
            for (label, primary, choice) in [(tr!("Compress", "Compactar"), true, true), (tr!("Cancel", "Cancelar"), false, false)] {
                let text_w = deco::line(ui, label, palette.medium_font(13.0), palette.text, 200.0).size().x;
                let rect = Rect::from_min_max(pos2(right - text_w - 30.0, footer.top()), pos2(right, footer.bottom()));
                let enabled = !primary || ready;
                let resp = deco::wide_button_icon(ui, palette, rect, label, None, label, "", primary, enabled);
                if enabled && resp.clicked() {
                    answer = Some(choice);
                }
                right = rect.left() - 8.0;
            }
            if enter && ready && answer.is_none() {
                answer = Some(true);
            }
        });
    if let Some(accepted) = answer {
        ctx.data_mut(|d| d.remove::<egui::text_edit::TextEditState>(egui::Id::unique("quack-compress-pw")));
        if !accepted {
            deco::wipe_secret_field(password);
        }
    }
    answer
}

/// Masked password prompt when extracting an encrypted archive.
pub fn archive_password_dialog(
    ctx: &egui::Context,
    palette: &Palette,
    archive_name: &str,
    password: &mut String,
    error: Option<&str>,
    fresh: &mut bool,
) -> Option<bool> {
    let (escape, enter) = deco::modal_keys(ctx, "senha-compactado");
    if escape {
        deco::wipe_secret_field(password);
        ctx.data_mut(|d| d.remove::<egui::text_edit::TextEditState>(egui::Id::unique("quack-archive-pw")));
        return Some(false);
    }
    let mut answer = None;
    deco::modal_scrim(ctx, palette, egui::Id::unique("quack-pw-scrim"));

    let dialog_w = palette.m.dialog_w * 0.78;
    Window::new("senha-compactado")
        .order(egui::Order::Foreground)
        .title_bar(false)
        .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
        .collapsible(false)
        .resizable(false)
        .fixed_size(vec2(dialog_w, 0.0))
        .frame(deco::panel_frame(palette))
        .show(ctx, |ui| {
            let width = dialog_w - 52.0;
            ui.set_width(width);
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let (title_rect, _) = ui.allocate_exact_size(vec2(width, 26.0), egui::Sense::hover());
            deco::label_in(ui, title_rect, tr!("Password-protected archive", "Compactado protegido por senha"), palette.medium_font(17.0), palette.text);
            let (sub_rect, _) = ui.allocate_exact_size(vec2(width, 22.0), egui::Sense::hover());
            deco::label_middle_in(ui, sub_rect, archive_name, palette.text_font(12.5), palette.text_tertiary);
            ui.add_space(12.0);
            let edit = egui::TextEdit::singleline(password)
                .id(egui::Id::unique("quack-archive-pw"))
                .password(true)
                .desired_width(width)
                .margin(egui::Margin::symmetric(10, 7))
                .show(ui);
            if *fresh {
                edit.response.request_focus();
                *fresh = false;
            }
            if let Some(err) = error {
                ui.add_space(6.0);
                let (err_rect, _) = ui.allocate_exact_size(vec2(width, 18.0), egui::Sense::hover());
                deco::label_in(ui, err_rect, err, palette.text_font(12.0), palette.danger);
            }
            ui.add_space(18.0);
            let ready = !password.is_empty();
            let (footer, _) = ui.allocate_exact_size(vec2(width, 34.0), egui::Sense::hover());
            let mut right = footer.right();
            for (label, primary, choice) in [(tr!("Extract", "Extrair"), true, true), (tr!("Cancel", "Cancelar"), false, false)] {
                let text_w = deco::line(ui, label, palette.medium_font(13.0), palette.text, 200.0).size().x;
                let rect = Rect::from_min_max(pos2(right - text_w - 30.0, footer.top()), pos2(right, footer.bottom()));
                let enabled = !primary || ready;
                let resp = deco::wide_button_icon(ui, palette, rect, label, None, label, "", primary, enabled);
                if enabled && resp.clicked() {
                    answer = Some(choice);
                }
                right = rect.left() - 8.0;
            }
            if enter && ready && answer.is_none() {
                answer = Some(true);
            }
        });
    if let Some(accepted) = answer {
        ctx.data_mut(|d| d.remove::<egui::text_edit::TextEditState>(egui::Id::unique("quack-archive-pw")));
        if !accepted {
            deco::wipe_secret_field(password);
        }
    }
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_dialog_leaves_the_ime_alone_once_focused() {
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx, crate::theme::Look::from_config(&qk_core::Config::default()));
        let palette = Palette::new(true);
        let mut text = "New folder".to_string();
        let mut fresh = true;
        let mut interrupted = Vec::new();
        for _ in 0..4 {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                name_dialog(ui.ctx(), &palette, "Agrupar", "Create", &mut text, &mut fresh);
            });
            output.textures_delta.clear();
            interrupted.push(output.platform_output.ime.map(|ime| ime.should_interrupt_composition));
        }
        assert!(
            interrupted[2..].iter().all(|i| *i == Some(false)),
            "the field restarts the input method: {interrupted:?}"
        );
    }
}
