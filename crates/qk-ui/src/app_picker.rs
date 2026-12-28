//! Pure application picker and asynchronous row-menu catalog snapshots.
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::{deco, theme::Palette};
use egui::{Rect, Sense, pos2, vec2};
use qk_core::apps::DesktopApp;

#[derive(Clone, Default)]
struct Menus {
    ready: HashMap<PathBuf, (Arc<Vec<DesktopApp>>, Instant)>,
    pending: HashSet<PathBuf>,
    wanted: Vec<PathBuf>,
}
fn menu_key() -> egui::Id {
    egui::Id::unique("quack-app-menus")
}
pub fn menu_apps(ctx: &egui::Context, path: &Path) -> Option<Arc<Vec<DesktopApp>>> {
    ctx.data_mut(|data| {
        let menus = data.get_temp_mut_or_default::<Menus>(menu_key());
        let ready = menus.ready.get(path).cloned();
        if ready
            .as_ref()
            .is_none_or(|(_, at)| at.elapsed() > Duration::from_secs(5))
            && menus.pending.insert(path.to_path_buf())
        {
            menus.wanted.push(path.to_path_buf());
        }
        ready.map(|(apps, _)| apps)
    })
}
pub fn take_wanted(ctx: &egui::Context) -> Vec<PathBuf> {
    ctx.data_mut(|data| {
        std::mem::take(&mut data.get_temp_mut_or_default::<Menus>(menu_key()).wanted)
    })
}
fn icons_key() -> egui::Id {
    egui::Id::unique("quack-app-icons")
}
/// An app's icon, once a worker has read it; kept for the whole session.
pub fn app_icon(ctx: &egui::Context, id: &str) -> Option<egui::TextureHandle> {
    ctx.data(|data| data.get_temp::<Arc<HashMap<String, egui::TextureHandle>>>(icons_key())?.get(id).cloned())
}
pub fn fill_menu(ctx: &egui::Context, path: PathBuf, apps: Vec<DesktopApp>, icons: Vec<(String, egui::ColorImage)>) {
    // Textures first: `load_texture` must not run inside `data_mut`.
    let textures: Vec<_> = icons
        .into_iter()
        .map(|(id, image)| {
            let texture = ctx.load_texture(format!("app-icon-{id}"), image, egui::TextureOptions::LINEAR);
            (id, texture)
        })
        .collect();
    if !textures.is_empty() {
        ctx.data_mut(|data| {
            let icons = data.get_temp_mut_or_default::<Arc<HashMap<String, egui::TextureHandle>>>(icons_key());
            Arc::make_mut(icons).extend(textures);
        });
    }
    ctx.data_mut(|data| {
        let menus = data.get_temp_mut_or_default::<Menus>(menu_key());
        menus.pending.remove(&path);
        if menus.ready.len() >= 64 {
            menus.ready.clear();
        }
        menus.ready.insert(path, (Arc::new(apps), Instant::now()));
    });
}
pub fn clear_menus(ctx: &egui::Context) {
    ctx.data_mut(|data| data.remove::<Menus>(menu_key()));
}

pub struct AppPicker {
    pub apps: Option<Vec<DesktopApp>>,
    pub mime: Option<String>,
    pub always: bool,
    extension: Option<String>,
    search: String,
    selected: Option<String>,
    fresh: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppPickerAction {
    Open(String),
    Cancel,
}
impl AppPicker {
    pub fn new(paths: &[PathBuf]) -> Self {
        let extension = paths
            .first()
            .and_then(|p| p.extension())
            .filter(|ext| paths.iter().all(|p| p.extension() == Some(ext)))
            .map(|ext| ext.to_string_lossy().into_owned());
        Self {
            apps: None,
            mime: None,
            always: false,
            extension,
            search: String::new(),
            selected: None,
            fresh: true,
        }
    }
    pub fn loaded(&mut self, apps: Vec<DesktopApp>, mime: Option<String>) {
        self.selected = apps.first().map(|app| app.id.clone());
        self.apps = Some(apps);
        self.mime = mime;
    }
}

pub fn show(
    ctx: &egui::Context,
    palette: &Palette,
    picker: &mut AppPicker,
) -> Option<AppPickerAction> {
    let (escape, enter, up, down) = ctx.input(|i| {
        (
            i.key_pressed(egui::Key::Escape),
            i.key_pressed(egui::Key::Enter),
            i.key_pressed(egui::Key::ArrowUp),
            i.key_pressed(egui::Key::ArrowDown),
        )
    });
    if escape {
        return Some(AppPickerAction::Cancel);
    }
    let mut action = None;
    let screen = ctx.content_rect();
    let height = (screen.height() - 230.0).clamp(90.0, 260.0);
    egui::Modal::new(egui::Id::unique("quack-app-picker"))
        .backdrop_color(palette.scrim)
        .frame(deco::panel_frame(palette))
        .show(ctx, |ui| {
            let width = (palette.m.dialog_w - 52.0).min(screen.width() - 80.0);
            ui.set_width(width);
            let (title, _) = ui.allocate_exact_size(vec2(width, 26.0), Sense::hover());
            deco::label_in(
                ui,
                title,
                tr!("Open with", "Abrir com"),
                palette.medium_font(17.0),
                palette.text,
            );
            ui.add_space(12.0);
            let response = ui.add(
                egui::TextEdit::singleline(&mut picker.search)
                    .hint_text(tr!("Search apps", "Buscar aplicativo"))
                    .font(palette.text_font(13.0))
                    .desired_width(width),
            );
            if picker.fresh {
                response.request_focus();
                picker.fresh = false;
            }
            let query = picker.search.to_lowercase();
            let filtered: Vec<_> = picker
                .apps
                .iter()
                .flatten()
                .filter(|app| app.name.to_lowercase().contains(&query))
                .collect();
            if !filtered
                .iter()
                .any(|app| Some(&app.id) == picker.selected.as_ref())
            {
                picker.selected = filtered.first().map(|app| app.id.clone());
            }
            if up || down {
                let at = filtered
                    .iter()
                    .position(|app| Some(&app.id) == picker.selected.as_ref())
                    .unwrap_or(0);
                let next = if down {
                    (at + 1).min(filtered.len().saturating_sub(1))
                } else {
                    at.saturating_sub(1)
                };
                picker.selected = filtered.get(next).map(|app| app.id.clone());
            }
            ui.add_space(12.0);
            egui::ScrollArea::vertical()
                .id_salt("app-picker-list")
                .min_scrolled_height(height)
                .max_height(height)
                .show(ui, |ui| {
                    ui.set_width(width);
                    if filtered.is_empty() {
                        ui.label(
                            egui::RichText::new(if picker.apps.is_none() {
                                tr!("Loading apps…", "Carregando aplicativos…")
                            } else {
                                tr!("No apps found", "Nenhum aplicativo encontrado")
                            })
                            .color(palette.text_secondary),
                        );
                    }
                    for app in &filtered {
                        let selected = picker.selected.as_ref() == Some(&app.id);
                        let (rect, response) = ui.allocate_exact_size(
                            vec2(width, palette.m.menu_item_h),
                            Sense::click(),
                        );
                        if selected || response.hovered() {
                            ui.painter().rect_filled(
                                rect,
                                egui::CornerRadius::same(palette.m.item_radius),
                                if selected {
                                    palette.selection
                                } else {
                                    palette.raised
                                },
                            );
                        }
                        deco::label_in(
                            ui,
                            rect.shrink2(vec2(10.0, 0.0)),
                            &app.name,
                            palette.text_font(13.0),
                            palette.text,
                        );
                        if response.clicked() {
                            picker.selected = Some(app.id.clone());
                        }
                        if response.double_clicked() {
                            action = Some(AppPickerAction::Open(app.id.clone()));
                        }
                        if selected && (up || down || response.changed()) {
                            response.scroll_to_me(Some(egui::Align::Center));
                        }
                    }
                });
            ui.add_space(14.0);
            let label = picker
                .extension
                .as_ref()
                .map(|ext| trf!("Always use for .{ext} files", "Usar sempre para arquivos .{ext}"))
                .unwrap_or_else(|| tr!("Always use for this file type", "Usar sempre para este tipo de arquivo").into());
            ui.add_enabled(
                picker.mime.is_some(),
                egui::Checkbox::new(&mut picker.always, label),
            );
            ui.add_space(18.0);
            let (footer, _) = ui.allocate_exact_size(vec2(width, 34.0), Sense::hover());
            let mut right = footer.right();
            for (label, primary) in [(tr!("Open", "Abrir"), true), (tr!("Cancel", "Cancelar"), false)] {
                let w = deco::line(ui, label, palette.medium_font(13.0), palette.text, 200.0)
                    .size()
                    .x
                    + 30.0;
                let rect =
                    Rect::from_min_max(pos2(right - w, footer.top()), pos2(right, footer.bottom()));
                let enabled = !primary || picker.selected.is_some();
                let clicked = ui
                    .add_enabled_ui(enabled, |ui| {
                        deco::wide_button(ui, palette, rect, label, label, "", primary)
                    })
                    .inner
                    .clicked();
                if clicked {
                    action = Some(if primary {
                        AppPickerAction::Open(picker.selected.clone().unwrap())
                    } else {
                        AppPickerAction::Cancel
                    });
                }
                right = rect.left() - 8.0;
            }
            if enter && action.is_none() {
                action = picker.selected.clone().map(AppPickerAction::Open);
            }
        });
    action
}
