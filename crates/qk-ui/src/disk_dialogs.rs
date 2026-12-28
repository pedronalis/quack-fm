//! A disk's dialogs: Format (name and format), the check's progress, the
//! password of an encrypted disk, and the pendrive an image is written onto.

use std::path::PathBuf;

use egui::{Align2, CornerRadius, Rect, Vec2, pos2, vec2};

use crate::deco;
use crate::icons::Icon;
use crate::theme::Palette;

/// The formats offered, as shown and as udisks names them.
pub const FORMATS: [(&str, &str); 4] = [("exFAT", "exfat"), ("FAT32", "vfat"), ("NTFS", "ntfs"), ("ext4", "ext4")];

pub struct FormatDialog {
    pub device: PathBuf,
    /// The sidebar's place for the disk.
    pub path: PathBuf,
    /// The disk's name now, for the title.
    pub name: String,
    pub size: u64,
    /// The new name, typed.
    pub label: String,
    /// Index into [`FORMATS`].
    pub format: usize,
    fresh: bool,
}

impl FormatDialog {
    /// Starts on the disk's own format when it is one of [`FORMATS`], else exFAT.
    pub fn new(device: PathBuf, path: PathBuf, name: String, size: u64, fstype: Option<&str>) -> Self {
        let format = FORMATS.iter().position(|(_, id)| Some(*id) == fstype).unwrap_or(0);
        Self { device, path, label: name.clone(), name, size, format, fresh: true }
    }

    pub fn fstype(&self) -> &'static str {
        FORMATS[self.format].1
    }
}

pub enum FormatAction {
    /// The name, as the format will hold it.
    Format(String),
    Cancel,
}

/// A modal panel `width` wide over a scrim that keeps clicks off the window.
pub(crate) fn dialog<R>(ctx: &egui::Context, palette: &Palette, id: &str, width: f32, body: impl FnOnce(&mut egui::Ui, f32) -> R) -> Option<R> {
    let response = egui::Modal::new(egui::Id::unique(id))
        .backdrop_color(palette.scrim)
        .frame(deco::panel_frame(palette))
        .show(ctx, |ui| {
            let inner = width - 52.0;
            ui.set_width(inner);
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            body(ui, inner)
        });
    Some(response.inner)
}

pub(crate) fn title(ui: &mut egui::Ui, palette: &Palette, width: f32, text: &str) {
    let (rect, _) = ui.allocate_exact_size(vec2(width, 26.0), egui::Sense::hover());
    deco::label_in(ui, rect, text, palette.medium_font(17.0), palette.text);
}

/// The footer's buttons, right to left; the index of the one clicked.
pub(crate) fn footer(ui: &mut egui::Ui, palette: &Palette, width: f32, buttons: &[(&str, bool, bool)]) -> Option<usize> {
    footer_h(ui, palette, width, 34.0, buttons)
}

/// [`footer`] with buttons `height` tall (30 for a small dialog).
pub(crate) fn footer_h(ui: &mut egui::Ui, palette: &Palette, width: f32, height: f32, buttons: &[(&str, bool, bool)]) -> Option<usize> {
    let (row, _) = ui.allocate_exact_size(vec2(width, height), egui::Sense::hover());
    let mut right = row.right();
    let mut clicked = None;
    for (index, (label, primary, enabled)) in buttons.iter().enumerate() {
        let text_w = deco::line(ui, label, palette.medium_font(13.0), palette.text, 200.0).size().x;
        let rect = Rect::from_min_max(pos2(right - text_w - 30.0, row.top()), pos2(right, row.bottom()));
        let response = deco::wide_button_icon(ui, palette, rect, label, None, label, "", *primary, *enabled);
        if *enabled && response.clicked() {
            clicked = Some(index);
        }
        right = rect.left() - 8.0;
    }
    clicked
}

/// A focused one-line field over `rect`; `fresh` selects all of it once.
/// The field's id, for forgetting what egui kept of it.
fn text_field(ui: &mut egui::Ui, palette: &Palette, rect: Rect, text: &mut String, secret: bool, fresh: &mut bool) -> egui::Id {
    text_field_in(ui, palette, rect, text, secret, fresh, palette.text_font(13.0))
}

/// [`text_field`] in `font`.
pub(crate) fn text_field_in(
    ui: &mut egui::Ui,
    palette: &Palette,
    rect: Rect,
    text: &mut String,
    secret: bool,
    fresh: &mut bool,
    font: egui::FontId,
) -> egui::Id {
    let radius = CornerRadius::same(palette.m.item_radius);
    ui.painter().rect_filled(rect, radius, palette.content);
    ui.painter().rect_stroke(rect, radius, egui::Stroke::new(1.5, palette.text), egui::StrokeKind::Outside);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(8.0, 0.0))));
    let response = child.add(
        egui::TextEdit::singleline(text)
            .password(secret)
            .frame(egui::Frame::NONE)
            .font(font)
            .text_color(palette.text)
            .align(Align2([egui::Align::Min, egui::Align::Center]))
            .desired_width(rect.width() - 16.0)
            .min_size(vec2(0.0, rect.height())),
    );
    let fresh_now = std::mem::take(fresh);
    if fresh_now {
        if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), response.id) {
            let all = text.chars().count();
            state.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(0),
                egui::text::CCursor::new(all),
            )));
            egui::TextEdit::store_state(ui.ctx(), response.id, state);
        }
    }
    // Request focus once on open so Tab can reach the remaining controls.
    if fresh_now {
        response.request_focus();
    }
    response.id
}

pub struct UnlockDialog {
    pub device: PathBuf,
    /// The sidebar's place for the disk.
    pub path: PathBuf,
    pub name: String,
    pub passphrase: String,
    /// The last try's answer ("Wrong password").
    pub error: Option<String>,
    fresh: bool,
}

impl UnlockDialog {
    pub fn new(device: PathBuf, path: PathBuf, name: String, error: Option<String>) -> Self {
        Self { device, path, name, passphrase: String::new(), error, fresh: true }
    }
}

pub enum UnlockAction {
    Unlock(String),
    Cancel,
}

/// "Unlock “Vault”": the password, hidden; Enter opens, Esc leaves.
pub fn unlock_dialog(ctx: &egui::Context, palette: &Palette, state: &mut UnlockDialog) -> Option<UnlockAction> {
    let (escape, enter) = deco::modal_keys(ctx, "quack-unlock");
    let heading = trf!("Unlock “{}”", "Desbloquear “{}”", state.name);
    dialog(ctx, palette, "quack-unlock", 440.0, |ui, width| {
        title(ui, palette, width, &heading);
        if let Some(error) = &state.error {
            ui.add_space(6.0);
            let (line, _) = ui.allocate_exact_size(vec2(width, 20.0), egui::Sense::hover());
            deco::label_in(ui, line, error, palette.text_font(13.0), palette.text);
        }
        ui.add_space(18.0);
        let label_w = 70.0;
        let (row, _) = ui.allocate_exact_size(vec2(width, palette.m.path_box_h), egui::Sense::hover());
        deco::label_in(ui, Rect::from_min_size(row.min, vec2(label_w, row.height())), tr!("Password", "Senha"), palette.text_font(13.0), palette.text_secondary);
        let field = Rect::from_min_max(pos2(row.left() + label_w, row.top()), row.max);
        let id = text_field(ui, palette, field, &mut state.passphrase, true, &mut state.fresh);
        ui.add_space(26.0);
        let ready = !state.passphrase.is_empty();
        let action = match footer(ui, palette, width, &[(tr!("Unlock", "Desbloquear"), true, ready), (tr!("Cancel", "Cancelar"), false, true)]) {
            _ if escape => Some(UnlockAction::Cancel),
            Some(1) => Some(UnlockAction::Cancel),
            Some(0) => Some(UnlockAction::Unlock(std::mem::take(&mut state.passphrase))),
            _ if enter && ready => Some(UnlockAction::Unlock(std::mem::take(&mut state.passphrase))),
            _ => None,
        };
        if action.is_some() {
            deco::wipe_secret_field(&mut state.passphrase);
            // The field's undo history holds copies of what was typed.
            ui.ctx().data_mut(|d| d.remove::<egui::text_edit::TextEditState>(id));
        }
        action
    })
    .flatten()
}

/// Format: the name and the format; Enter formats, Esc leaves.
pub fn format_dialog(ctx: &egui::Context, palette: &Palette, state: &mut FormatDialog) -> Option<FormatAction> {
    let (escape, enter) = deco::modal_keys(ctx, "quack-format");
    if escape {
        return Some(FormatAction::Cancel);
    }
    let checked = qk_core::disks::label_for(state.fstype(), &state.label);
    let heading = trf!("Format “{}”", "Formatar “{}”", state.name);
    let warning = match &checked {
        Ok(_) => trf!("All {} will be erased.", "Tudo nos {} será apagado.", qk_core::format_size(state.size)),
        Err(reason) => reason.clone(),
    };
    dialog(ctx, palette, "quack-format", 540.0, |ui, width| {
        title(ui, palette, width, &heading);
        ui.add_space(6.0);
        let (line, _) = ui.allocate_exact_size(vec2(width, 20.0), egui::Sense::hover());
        let color = if checked.is_ok() { palette.text_secondary } else { palette.danger };
        deco::label_in(ui, line, &warning, palette.text_font(13.0), color);
        ui.add_space(18.0);

        let label_w = 84.0;
        let (row, _) = ui.allocate_exact_size(vec2(width, palette.m.path_box_h), egui::Sense::hover());
        deco::label_in(ui, Rect::from_min_size(row.min, vec2(label_w, row.height())), tr!("Name", "Nome"), palette.text_font(13.0), palette.text_secondary);
        let field = Rect::from_min_max(pos2(row.left() + label_w, row.top()), row.max);
        text_field(ui, palette, field, &mut state.label, false, &mut state.fresh);
        ui.add_space(14.0);
        let (row, _) = ui.allocate_exact_size(vec2(width, 30.0), egui::Sense::hover());
        deco::label_in(ui, Rect::from_min_size(row.min, vec2(label_w, row.height())), tr!("Format", "Formato"), palette.text_font(13.0), palette.text_secondary);
        let names: Vec<&str> = FORMATS.iter().map(|(name, _)| *name).collect();
        if let Some(picked) = deco::segmented(ui, palette, pos2(row.left() + label_w, row.top()), "quack-format-kind", &names, state.format) {
            state.format = picked;
        }
        ui.add_space(26.0);
        let ready = checked.is_ok();
        let clicked = footer(ui, palette, width, &[(tr!("Format", "Formatar"), true, ready), (tr!("Cancel", "Cancelar"), false, true)]);
        match (clicked, &checked) {
            (Some(1), _) => Some(FormatAction::Cancel),
            (Some(0), Ok(label)) => Some(FormatAction::Format(label.clone())),
            (None, Ok(label)) if enter => Some(FormatAction::Format(label.clone())),
            _ => None,
        }
    })
    .flatten()
}

/// "Checking “X”" with its bar; `progress` is unknown while udisks gives
/// none (the bar then sweeps). True once Cancel is pressed.
pub fn check_dialog(ctx: &egui::Context, palette: &Palette, name: &str, progress: Option<f32>) -> bool {
    let (escape, _) = deco::modal_keys(ctx, "quack-check");
    let heading = trf!("Checking “{name}”", "Verificando “{name}”");
    let cancel = dialog(ctx, palette, "quack-check", 460.0, |ui, width| {
        title(ui, palette, width, &heading);
        ui.add_space(20.0);
        let (row, _) = ui.allocate_exact_size(vec2(width, 18.0), egui::Sense::hover());
        let percent_w = 44.0;
        let track = Rect::from_min_max(
            pos2(row.left(), row.center().y - 2.0),
            pos2(row.right() - percent_w, row.center().y + 2.0),
        );
        let painter = ui.painter();
        painter.rect_filled(track, CornerRadius::same(2), palette.raised);
        match progress {
            Some(done) if done.is_finite() => {
                let done = done.clamp(0.0, 1.0);
                let fill = Rect::from_min_max(track.min, pos2(track.left() + track.width() * done, track.bottom()));
                painter.rect_filled(fill, CornerRadius::same(2), palette.text);
                let at = Rect::from_min_max(pos2(track.right(), row.top()), row.max);
                deco::label_right(ui, at, &format!("{} %", (done * 100.0).round()), palette.text_font(12.0), palette.text_tertiary);
            }
            _ => {
                // A third of the track sweeping across while the length is unknown.
                if ui.ctx().global_style().animation_time == 0.0 {
                    let seg = track.width() / 3.0;
                    let left = track.center().x - seg * 0.5;
                    let fill = Rect::from_min_max(pos2(left, track.top()), pos2(left + seg, track.bottom()));
                    painter.rect_filled(fill, CornerRadius::same(2), palette.text);
                } else {
                    let t = (ui.input(|i| i.time) * 0.6).fract() as f32;
                    let seg = track.width() / 3.0;
                    let left = track.left() - seg + (track.width() + seg) * t;
                    let fill = Rect::from_min_max(pos2(left.max(track.left()), track.top()), pos2((left + seg).min(track.right()), track.bottom()));
                    painter.rect_filled(fill, CornerRadius::same(2), palette.text);
                    ui.ctx().request_repaint();
                }
            }
        }
        ui.add_space(26.0);
        footer(ui, palette, width, &[(tr!("Cancel", "Cancelar"), false, true)]).is_some()
    });
    escape || cancel == Some(true)
}

pub struct WriteDialog {
    pub image: PathBuf,
    /// The image's file name, for the title.
    pub name: String,
    /// The disks it fits on; `None` while they are read.
    pub targets: Option<Vec<qk_core::disks::Drive>>,
    pub picked: Option<usize>,
}

impl WriteDialog {
    pub fn new(image: PathBuf) -> Self {
        let name = image.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        Self { image, name, targets: None, picked: None }
    }
}

pub enum WriteAction {
    /// The disk picked, to be written over.
    Write(qk_core::disks::Drive),
    Cancel,
}

/// "Write “X.iso”": the pendrives it fits on, none picked until clicked
/// (or ↑↓); Enter writes, Esc leaves.
pub fn write_dialog(ctx: &egui::Context, palette: &Palette, state: &mut WriteDialog) -> Option<WriteAction> {
    let (escape, enter) = deco::modal_keys(ctx, "quack-write");
    let (down, up) = ctx.input(|i| (i.key_pressed(egui::Key::ArrowDown), i.key_pressed(egui::Key::ArrowUp)));
    if escape {
        return Some(WriteAction::Cancel);
    }
    let count = state.targets.as_ref().map_or(0, Vec::len);
    if count > 0 && (down || up) {
        state.picked = Some(match (state.picked, down) {
            (None, true) => 0,
            (None, false) => count - 1,
            (Some(at), true) => (at + 1).min(count - 1),
            (Some(at), false) => at.saturating_sub(1),
        });
    }
    let heading = trf!("Write “{}”", "Gravar “{}”", state.name);
    dialog(ctx, palette, "quack-write", 540.0, |ui, width| {
        title(ui, palette, width, &heading);
        ui.add_space(6.0);
        let (line, _) = ui.allocate_exact_size(vec2(width, 20.0), egui::Sense::hover());
        deco::label_in(ui, line, tr!("Everything on the chosen USB drive will be erased.", "Tudo no pendrive escolhido será apagado."), palette.text_font(13.0), palette.text_secondary);
        ui.add_space(18.0);
        let targets = state.targets.as_deref().unwrap_or_default();
        if state.targets.is_some() && targets.is_empty() {
            let (row, _) = ui.allocate_exact_size(vec2(width, 44.0), egui::Sense::hover());
            let text = Rect::from_min_max(pos2(row.left() + 12.0, row.top()), row.max);
            deco::label_in(ui, text, tr!("No USB drive with room for the image", "Nenhum pendrive com espaço para a imagem"), palette.text_font(13.0), palette.text_tertiary);
        }
        for (index, drive) in targets.iter().enumerate() {
            if index > 0 {
                ui.add_space(4.0);
            }
            let (row, response) = ui.allocate_exact_size(vec2(width, 44.0), egui::Sense::click());
            if response.clicked() {
                state.picked = Some(index);
            }
            let picked = state.picked == Some(index);
            let hover = (egui::Id::unique(("quack-write-row", &drive.device)), response.hovered());
            deco::row_bg(ui, ui.painter(), row, palette, picked, hover);
            let icon = Rect::from_center_size(pos2(row.left() + 12.0 + 7.5, row.center().y), vec2(15.0, 15.0));
            crate::icons::paint(ui.painter(), icon, Icon::Drive, deco::row_icon(palette, picked));
            let check = Rect::from_center_size(pos2(row.right() - 12.0 - 7.5, row.center().y), vec2(15.0, 15.0));
            if picked {
                crate::icons::paint(ui.painter(), check, Icon::Check, palette.text);
            }
            let detail_right = Rect::from_min_max(pos2(row.left(), row.top()), pos2(check.left() - 12.0, row.bottom()));
            let detail = deco::label_right(ui, detail_right, &drive.detail, palette.text_font(12.0), palette.text_tertiary);
            let font = if picked { palette.medium_font(13.0) } else { palette.text_font(13.0) };
            let name = Rect::from_min_max(pos2(icon.right() + 12.0, row.top()), pos2(detail.left() - 12.0, row.bottom()));
            deco::label_in(ui, name, &drive.name, font, deco::row_text(palette, picked));
        }
        ui.add_space(26.0);
        let chosen = state.picked.and_then(|at| targets.get(at)).cloned();
        match footer(ui, palette, width, &[(tr!("Write", "Gravar"), true, chosen.is_some()), (tr!("Cancel", "Cancelar"), false, true)]) {
            Some(1) => Some(WriteAction::Cancel),
            Some(0) => chosen.map(WriteAction::Write),
            _ if enter => chosen.map(WriteAction::Write),
            _ => None,
        }
    })
    .flatten()
}
