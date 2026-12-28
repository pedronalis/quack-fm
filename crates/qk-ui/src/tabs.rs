//! Tab strip: the duck mark, the tabs, a new-tab button and the window controls.
//! The window is undecorated, so the empty part of the strip also drags it.

use std::path::PathBuf;

use egui::{CornerRadius, CursorIcon, Id, Rect, Sense, Stroke, TextureHandle, Ui, Vec2, pos2, vec2};

use crate::deco;
use crate::dnd;
use crate::icons::{Icon, paint};
use crate::theme::Palette;

pub struct TabInfo {
    pub title: String,
    pub active: bool,
    pub pinned: bool,
    /// A folder, or the gear of Settings.
    pub icon: Icon,
    /// The folder it shows; items dropped on the tab go there.
    pub dir: Option<PathBuf>,
}

/// How long items held over a tab take to open it.
const SPRING_SECS: f64 = 0.6;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TabAction {
    Select(usize),
    /// Items let go on a tab: they move into its folder, or copy with Ctrl.
    Drop(dnd::Dropped),
    Close(usize),
    CloseOthers(usize),
    CloseRight(usize),
    Duplicate(usize),
    TogglePin(usize),
    ReopenClosed,
    Reorder { from: usize, to: usize },
    New,
    Minimize,
    ToggleMaximize,
    CloseWindow,
    NewWindow,
    /// The tab leaves for a window of its own.
    MoveToWindow(usize),
}

const MARK_SVG: &[u8] = include_bytes!("../../../assets/brand/quack-mark.svg");

/// The duck mark as a white texture `side` points wide, tinted when drawn.
/// Drawn from the vector at the screen's own pixel size, once per size: a
/// small bitmap scaled up goes soft on a large or scaled screen.
pub(crate) fn mark(ui: &Ui, side: f32) -> Option<TextureHandle> {
    let px = (side * ui.ctx().pixels_per_point()).round().max(1.0) as u32;
    let id = Id::unique(("quack-mark-texture", px));
    if let Some(texture) = ui.ctx().data(|d| d.get_temp::<TextureHandle>(id)) {
        return Some(texture);
    }
    let (image, _) = qk_media::thumb::svg_data_without_fonts(MARK_SVG, px)?;
    let image = image.to_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    let texture = ui.ctx().load_texture(
        format!("quack-mark-{px}"),
        egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw()),
        egui::TextureOptions::LINEAR,
    );
    ui.ctx().data_mut(|d| d.insert_temp(id, texture.clone()));
    Some(texture)
}

/// A tab as a drop target: its folder takes the items let go on it, and
/// items held over it for [`SPRING_SECS`] open it, to drop deeper inside.
fn drop_on(
    ui: &Ui,
    painter: &egui::Painter,
    palette: &Palette,
    response: &egui::Response,
    tab: &TabInfo,
    index: usize,
    actions: &mut Vec<TabAction>,
) {
    let spring = Id::unique((ui.ctx().viewport_id(), ("quack-tab-spring", index)));
    let Some(dir) = &tab.dir else { return };
    let takes = |c: &dnd::Carried| dnd::takes(dir, &c.paths);
    if response.dnd_hover_payload::<dnd::Carried>().is_some_and(|c| takes(&c)) {
        dnd::drop_ring(painter, palette, response.rect, 8);
        let now = ui.input(|i| i.time);
        let since = ui.ctx().data_mut(|d| *d.get_temp_mut_or_insert_with(spring, || now));
        if !tab.active {
            if now - since >= SPRING_SECS {
                actions.push(TabAction::Select(index));
            } else {
                ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(SPRING_SECS - (now - since)));
            }
        }
    } else {
        ui.ctx().data_mut(|d| d.remove::<f64>(spring));
    }
    if let Some(carried) = response.dnd_release_payload::<dnd::Carried>().filter(|c| takes(c)) {
        actions.push(TabAction::Drop(dnd::Dropped { paths: carried.paths.clone(), target: dir.clone() }));
    }
}

/// `new_tab` false leaves out the + (the file picker has a single tab).
pub fn show(ui: &mut Ui, palette: &Palette, tabs: &[TabInfo], new_tab: bool, can_reopen: bool) -> Vec<TabAction> {
    let rect = ui.max_rect();
    let painter = ui.painter().clone();
    painter.rect_filled(rect, CornerRadius::ZERO, palette.chrome);
    let mut actions = Vec::new();

    if let Some(texture) = mark(ui, 22.0) {
        let mark_rect = Rect::from_center_size(pos2(rect.left() + 24.0, rect.center().y), Vec2::splat(22.0));
        painter.image(
            texture.id(),
            mark_rect,
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            palette.text,
        );
    }

    // Window controls on the right, full height.
    let controls = [
        (Icon::Minimize, TabAction::Minimize),
        (Icon::Maximize, TabAction::ToggleMaximize),
        (Icon::Close, TabAction::CloseWindow),
    ];
    let controls_left = rect.right() - 44.0 * controls.len() as f32;
    for (i, (icon, action)) in controls.iter().enumerate() {
        let button = Rect::from_min_size(pos2(controls_left + i as f32 * 44.0, rect.top()), vec2(44.0, rect.height()));
        let response = ui.interact(button, Id::unique(("quack-window", i)), Sense::click());
        let label = match action {
            TabAction::Minimize => tr!("Minimize window", "Minimizar janela"),
            TabAction::ToggleMaximize => tr!("Maximize window", "Maximizar janela"),
            TabAction::CloseWindow => tr!("Close window", "Fechar janela"),
            _ => "",
        };
        if !label.is_empty() {
            response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
        }
        if response.hovered() {
            painter.rect_filled(button, CornerRadius::ZERO, palette.raised);
        }
        let color = if response.hovered() { palette.text } else { palette.text_tertiary };
        paint(&painter, Rect::from_center_size(button.center(), Vec2::splat(16.0)), *icon, color);
        if response.clicked() {
            actions.push(action.clone());
        }
    }

    // Tabs: pinned tabs stay compact on the left; regular tabs cap at 180.
    let font = palette.medium_font(13.0);
    let mut x = rect.left() + 48.0;
    let tab_h = 30.0;
    let room = (controls_left - 48.0 - x).max(80.0);
    let pinned_w = 40.0;
    let pinned_total = tabs.iter().filter(|t| t.pinned).count() as f32 * pinned_w;
    let regular_room = (room - pinned_total).max(64.0);
    let natural: Vec<f32> = tabs
        .iter()
        .map(|tab| {
            if tab.pinned {
                pinned_w
            } else {
                let text = deco::line(ui, &tab.title, font.clone(), palette.text, 400.0).size().x;
                (12.0 + 14.0 + 8.0 + text + 8.0 + 18.0 + 8.0).min(180.0)
            }
        })
        .collect();
    let regular_total: f32 = tabs.iter().zip(&natural).filter(|(t, _)| !t.pinned).map(|(_, w)| *w).sum();
    let shrink = if regular_total > regular_room { regular_room / regular_total } else { 1.0 };

    let drag_id = Id::unique((ui.ctx().viewport_id(), "quack-tab-drag"));
    let mut dragging: Option<usize> = ui.ctx().data(|d| d.get_temp(drag_id)).filter(|&i: &usize| i < tabs.len());
    let carrying_files = egui::DragAndDrop::payload::<dnd::Carried>(ui.ctx()).is_some();
    if carrying_files {
        dragging = None;
        ui.ctx().data_mut(|d| d.remove::<usize>(drag_id));
    }
    let mut tab_rects: Vec<Rect> = Vec::with_capacity(tabs.len());
    let max_tabs_right = (controls_left - 38.0).max(x);
    let regular_count = tabs.iter().filter(|t| !t.pinned).count();
    let min_regular_w = if regular_count > 0 {
        (regular_room / regular_count as f32).clamp(28.0, 64.0)
    } else {
        64.0
    };

    for (index, tab) in tabs.iter().enumerate() {
        let width = if tab.pinned {
            pinned_w
        } else {
            (natural[index] * shrink).max(min_regular_w)
        };
        let remaining = max_tabs_right - x;
        if remaining < 24.0 && index > 0 {
            break;
        }
        let width = width.min(remaining.max(24.0));
        let tab_rect = Rect::from_min_size(pos2(x, rect.bottom() - tab_h), vec2(width, tab_h));
        tab_rects.push(tab_rect);
        let sense = if new_tab && tabs.len() > 1 { Sense::click_and_drag() } else { Sense::click() };
        let response = ui.interact(tab_rect, Id::unique((ui.ctx().viewport_id(), ("quack-tab", index))), sense);
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Tab, true, &tab.title));
        if new_tab && response.drag_started_by(egui::PointerButton::Primary) && !carrying_files {
            dragging = Some(index);
            ui.ctx().data_mut(|d| d.insert_temp(drag_id, index));
        }
        let close_rect =
            Rect::from_center_size(pos2(tab_rect.right() - 17.0, tab_rect.center().y), Vec2::splat(18.0));
        let close = (new_tab && !tab.pinned)
            .then(|| {
                let r = ui.interact(close_rect, Id::unique((ui.ctx().viewport_id(), ("quack-tab-close", index))), Sense::click());
                r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, trf!("Close tab {}", "Fechar aba {}", tab.title)));
                r
            });

        let top = CornerRadius { nw: 8, ne: 8, sw: 0, se: 0 };
        if tab.active {
            painter.rect_filled(tab_rect, top, palette.content);
        } else if response.hovered() || close.as_ref().is_some_and(|c| c.hovered()) {
            painter.rect_filled(tab_rect, top, palette.hover);
        } else if index > 0 && !tabs[index - 1].active {
            painter.line_segment(
                [pos2(tab_rect.left(), tab_rect.top() + 8.0), pos2(tab_rect.left(), tab_rect.bottom() - 8.0)],
                Stroke::new(palette.hairline(), palette.separator),
            );
        }

        let color = if tab.active {
            palette.text
        } else if response.hovered() {
            palette.text_secondary
        } else {
            palette.text_tertiary
        };
        if tab.pinned {
            paint(
                &painter,
                Rect::from_center_size(tab_rect.center(), Vec2::splat(14.0)),
                tab.icon,
                color,
            );
            // Tiny monochrome dot marks a pinned tab cleanly without clutter.
            painter.circle_filled(pos2(tab_rect.right() - 8.0, tab_rect.top() + 8.0), 2.0, palette.text_tertiary);
            response.clone().on_hover_text(&tab.title);
        } else {
            paint(
                &painter,
                Rect::from_center_size(pos2(tab_rect.left() + 19.0, tab_rect.center().y), Vec2::splat(14.0)),
                tab.icon,
                color,
            );
            let text_rect =
                Rect::from_min_max(pos2(tab_rect.left() + 34.0, tab_rect.top()), pos2(close_rect.left() - 4.0, tab_rect.bottom()));
            let (_, truncated) = deco::label_middle_in(ui, text_rect, &tab.title, font.clone(), color);
            if truncated {
                response.clone().on_hover_text(&tab.title);
            }
            if let Some(close) = &close {
                if tab.active || response.hovered() || close.hovered() {
                    if close.hovered() {
                        painter.rect_filled(close_rect, CornerRadius::same(5), palette.raised);
                    }
                    let cross = if close.hovered() { palette.text } else { palette.text_tertiary };
                    paint(&painter, Rect::from_center_size(close_rect.center(), Vec2::splat(14.0)), Icon::Close, cross);
                }
            }
        }

        // Pinned tabs ignore accidental middle-click / X closes.
        let close_clicked = close.as_ref().is_some_and(|c| c.clicked() || c.middle_clicked());
        if new_tab && !tab.pinned && (close_clicked || response.middle_clicked()) {
            actions.push(TabAction::Close(index));
        } else if response.clicked() {
            actions.push(TabAction::Select(index));
        }
        if response.hovered() || close.as_ref().is_some_and(|c| c.hovered()) {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        if new_tab {
            let has_others_closable = tabs.iter().enumerate().any(|(i, t)| i != index && !t.pinned);
            let has_right_closable = tabs.iter().skip(index + 1).any(|t| !t.pinned);
            response.context_menu(|ui| {
                let state = crate::menu::TabMenuState {
                    several: tabs.len() > 1,
                    pinned: tab.pinned,
                    has_others_closable,
                    has_right_closable,
                    can_reopen,
                };
                actions.extend(crate::menu::tab_menu(ui, palette, state).and_then(|picked| match picked {
                    crate::menu::MenuAction::NewTab => Some(TabAction::New),
                    crate::menu::MenuAction::NewWindow => Some(TabAction::NewWindow),
                    crate::menu::MenuAction::MoveTabToWindow => Some(TabAction::MoveToWindow(index)),
                    crate::menu::MenuAction::DuplicateTab => Some(TabAction::Duplicate(index)),
                    crate::menu::MenuAction::TogglePinTab => Some(TabAction::TogglePin(index)),
                    crate::menu::MenuAction::CloseOtherTabs => Some(TabAction::CloseOthers(index)),
                    crate::menu::MenuAction::CloseTabsRight => Some(TabAction::CloseRight(index)),
                    crate::menu::MenuAction::ReopenClosedTab => Some(TabAction::ReopenClosed),
                    crate::menu::MenuAction::CloseTab => Some(TabAction::Close(index)),
                    _ => None,
                }));
            });
        }
        drop_on(ui, &painter, palette, &response, tab, index, &mut actions);
        x += width;
    }

    // Horizontal reorder inside the strip, or vertical tear-off into a new window.
    if let Some(from) = dragging {
        let (down, pos) = ui.input(|i| (i.pointer.primary_down(), i.pointer.latest_pos()));
        if let Some(pos) = pos {
            let tear_off = (pos.y - rect.center().y).abs() > 42.0 && tabs.len() > 1;
            let pinned_count = tabs.iter().filter(|t| t.pinned).count();
            let (lo, hi) = if tabs[from].pinned {
                (0, pinned_count.saturating_sub(1))
            } else {
                (pinned_count, tabs.len().saturating_sub(1))
            };
            let mut target = from;
            if !tear_off && lo <= hi && !tab_rects.is_empty() {
                let hi = hi.min(tab_rects.len() - 1);
                let lo = lo.min(hi);
                target = tab_rects
                    .iter()
                    .enumerate()
                    .skip(lo)
                    .take(hi - lo + 1)
                    .find(|(_, r)| pos.x < r.center().x)
                    .map_or(hi, |(i, _)| i);
                if down && target != from {
                    let edge_x = if target < from {
                        tab_rects[target].left()
                    } else {
                        tab_rects[target].right()
                    };
                    painter.line_segment(
                        [pos2(edge_x, rect.bottom() - tab_h + 2.0), pos2(edge_x, rect.bottom() - 2.0)],
                        Stroke::new(2.0, palette.text),
                    );
                }
            }
            if tear_off && down {
                ui.ctx().set_cursor_icon(CursorIcon::Move);
            }
            if !down {
                ui.ctx().data_mut(|d| d.remove::<usize>(drag_id));
                if tear_off {
                    actions.push(TabAction::MoveToWindow(from));
                } else if target != from {
                    actions.push(TabAction::Reorder { from, to: target });
                }
            }
        } else if !down {
            ui.ctx().data_mut(|d| d.remove::<usize>(drag_id));
        }
    }

    let plus_rect = Rect::from_center_size(pos2(x + 18.0, rect.center().y), Vec2::splat(28.0));
    if new_tab {
        let plus = ui.interact(plus_rect, Id::unique("quack-tab-new"), Sense::click());
        plus.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tr!("New tab", "Nova aba")));
        if plus.hovered() {
            painter.rect_filled(plus_rect, CornerRadius::same(7), palette.raised);
        }
        let color = if plus.hovered() { palette.text } else { palette.text_tertiary };
        paint(&painter, Rect::from_center_size(plus_rect.center(), Vec2::splat(16.0)), Icon::Plus, color);
        if plus.clicked() {
            actions.push(TabAction::New);
        }
    }

    // The rest of the strip moves the window; double click maximizes.
    let drag_rect = Rect::from_min_max(pos2(plus_rect.right() + 6.0, rect.top()), pos2(controls_left, rect.bottom()));
    if drag_rect.width() > 10.0 {
        let drag = ui.interact(drag_rect, Id::unique("quack-drag"), Sense::click_and_drag());
        if drag.drag_started() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        if drag.double_clicked() {
            actions.push(TabAction::ToggleMaximize);
        }
    }

    actions
}
