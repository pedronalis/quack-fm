//! Toolbar: navigation, the folder trail, view switch, sort, search and the ⋯ menu.
//! The window is undecorated, so this module also owns resizing.

use std::path::PathBuf;

use egui::{CornerRadius, CursorIcon, Id, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};

use qk_core::group::GroupBy;
use qk_core::{SortKey, SortOrder};

use crate::deco;
use crate::icons::{Icon, paint};
use crate::menu::{self, MenuAction};
use crate::theme::Palette;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewMode {
    Columns,
    Icons,
    List,
    Gallery,
}

impl ViewMode {
    fn icon(self) -> Icon {
        match self {
            Self::Columns => Icon::Columns,
            Self::Icons => Icon::Grid,
            Self::List => Icon::List,
            Self::Gallery => Icon::Gallery,
        }
    }
}

pub struct ChromeState {
    pub title: String,
    /// Folder trail of the focused directory, outermost first.
    pub crumbs: Vec<(String, PathBuf)>,
    pub can_back: bool,
    pub can_forward: bool,
    pub view: ViewMode,
    /// View modes the switch offers, in order.
    pub views: Vec<ViewMode>,
    pub maximized: bool,
    pub sort: SortKey,
    pub order: SortOrder,
    /// See [`menu::MenuContext::group`].
    pub group: Option<GroupBy>,
    pub search: String,
    /// Set by the app to grab focus once (Ctrl+F).
    pub search_focus: bool,
    /// Whether a file or folder is selected (enables the ⋯ items that act on it).
    pub has_selection: bool,
    pub can_paste: bool,
    pub paste_count: usize,
    pub can_undo: bool,
    pub can_redo: bool,
    pub split: bool,
    pub pane_open: bool,
    pub show_hidden: bool,
    /// What the empty search field says.
    pub search_hint: String,
    /// Go to folder: the trail is a path field while this is set.
    pub path: Option<crate::path_box::PathBox>,
}

impl ChromeState {
    pub fn new(title: String) -> Self {
        Self {
            title,
            crumbs: Vec::new(),
            can_back: false,
            can_forward: false,
            view: ViewMode::Columns,
            views: vec![ViewMode::Columns, ViewMode::List, ViewMode::Icons, ViewMode::Gallery],
            maximized: false,
            sort: SortKey::Name,
            order: SortOrder::Ascending,
            group: None,
            search: String::new(),
            search_focus: false,
            has_selection: false,
            can_paste: false,
            paste_count: 0,
            can_undo: false,
            can_redo: false,
            split: false,
            pane_open: false,
            show_hidden: false,
            search_hint: String::new(),
            path: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChromeAction {
    Back,
    Forward,
    Navigate(PathBuf),
    /// Items let go on a breadcrumb folder.
    Drop(crate::dnd::Dropped),
    SetView(ViewMode),
    Menu(MenuAction),
    Path(crate::path_box::PathAction),
    /// A click on the trail's empty end or on the folder itself: the trail
    /// becomes the path, to copy or to write over.
    EditPath,
    /// Toolbar button or Alt+P: toggle the right preview pane.
    TogglePane,
}

pub fn top_bar(ui: &mut Ui, palette: &Palette, state: &mut ChromeState) -> Vec<ChromeAction> {
    let mut actions = Vec::new();
    let rect = ui.max_rect();
    let painter = ui.painter().clone();
    let cy = rect.center().y;

    painter.rect_filled(rect, CornerRadius::ZERO, palette.toolbar);
    deco::rule(
        &painter,
        pos2(rect.left(), rect.bottom() - 0.5),
        pos2(rect.right(), rect.bottom() - 0.5),
        palette.separator,
        palette,
    );

    // --- left: back / forward ----------------------------------------------
    let back_rect = Rect::from_center_size(pos2(rect.left() + 27.0, cy), Vec2::splat(30.0));
    if deco::icon_button_labeled(ui, palette, back_rect, "back", tr!("Back", "Voltar"), Icon::Back, state.can_back).clicked() && state.can_back {
        actions.push(ChromeAction::Back);
    }
    let fwd_rect = Rect::from_center_size(pos2(back_rect.right() + 18.0, cy), Vec2::splat(30.0));
    if deco::icon_button_labeled(ui, palette, fwd_rect, "fwd", tr!("Forward", "Avançar"), Icon::Forward, state.can_forward).clicked()
        && state.can_forward
    {
        actions.push(ChromeAction::Forward);
    }

    // --- right side, laid out from the edge --------------------------------
    let dots_rect = Rect::from_center_size(pos2(rect.right() - 12.0 - 15.0, cy), Vec2::splat(30.0));
    let pane_rect = Rect::from_center_size(pos2(dots_rect.left() - 20.0, cy), Vec2::splat(30.0));
    let search_w = if rect.width() < 900.0 {
        (rect.width() - 560.0).clamp(110.0, 220.0)
    } else if rect.width() < 1100.0 {
        220.0
    } else {
        300.0
    };
    let search_rect = Rect::from_min_max(
        pos2(pane_rect.left() - 10.0 - search_w, cy - 15.0),
        pos2(pane_rect.left() - 10.0, cy + 15.0),
    );
    let sort_label = state.sort.label();
    let sort_text_w = deco::line(ui, sort_label, palette.medium_font(13.0), palette.text, 120.0).size().x;
    let sort_w = 8.0 + 16.0 + 6.0 + sort_text_w + 10.0;
    let sort_rect =
        Rect::from_min_max(pos2(search_rect.left() - 10.0 - sort_w, cy - 15.0), pos2(search_rect.left() - 10.0, cy + 15.0));
    let seg_w = 4.0 + state.views.len() as f32 * 34.0;
    let seg_rect =
        Rect::from_min_max(pos2(sort_rect.left() - 12.0 - seg_w, cy - 16.0), pos2(sort_rect.left() - 12.0, cy + 16.0));

    // Sort control.
    let sort_response = ui.interact(sort_rect, Id::unique("quack-sort"), Sense::click());
    sort_response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tr!("Sort", "Ordenar")));
    let sort_open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&sort_response));
    sort_control(ui, &painter, palette, sort_rect, sort_response.hovered() || sort_open, state);
    egui::Popup::menu(&sort_response).width(palette.m.menu_w).show(|ui| {
        if let Some(action) = menu::sort_menu(ui, palette, (state.sort, state.order, state.group)) {
            actions.push(ChromeAction::Menu(action));
        }
    });

    search_field(ui, &painter, palette, search_rect, state);
    view_switch(ui, &painter, palette, seg_rect, state, &mut actions);

    let pane_btn = deco::icon_button_labeled(ui, palette, pane_rect, "pane-toggle", tr!("Preview panel", "Painel de prévia"), Icon::Pane, true);
    if state.pane_open {
        painter.rect_filled(pane_rect, CornerRadius::same(palette.m.icon_button_radius), palette.raised);
        paint(
            &painter,
            Rect::from_center_size(pane_rect.center(), Vec2::splat(16.0)),
            Icon::Pane,
            palette.text,
        );
    }
    if pane_btn.on_hover_text(tr!("Preview panel (Alt+P)", "Painel de prévia (Alt+P)")).clicked() {
        actions.push(ChromeAction::TogglePane);
    }

    let dots = deco::icon_button_labeled(ui, palette, dots_rect, "menu", tr!("More options", "Mais opções"), Icon::Dots, true);
    egui::Popup::menu(&dots).width(palette.m.menu_w).show(|ui| {
        let cx = menu::MenuContext {
            sort: state.sort,
            order: state.order,
            group: state.group,
            view: state.view,
            show_hidden: state.show_hidden,
            can_paste: state.can_paste,
            paste_count: state.paste_count,
            recent: false,
            can_undo: state.can_undo,
            can_redo: state.can_redo,
            split: state.split,
        };
        if let Some(action) = menu::more_menu(ui, palette, cx, state.has_selection) {
            actions.push(ChromeAction::Menu(action));
        }
    });

    // --- the folder trail, between the arrows and the switch ----------------
    let trail_left = fwd_rect.right() + 14.0;
    let trail_right = (seg_rect.left() - 16.0).max(trail_left + 1.0);
    let trail = Rect::from_min_max(pos2(trail_left, rect.top()), pos2(trail_right, rect.bottom()));
    if let Some(path_box) = state.path.as_mut() {
        if let Some(action) = crate::path_box::show(ui, palette, trail, path_box) {
            actions.push(ChromeAction::Path(action));
        }
    } else {
        match breadcrumbs(ui, &painter, palette, trail, &state.crumbs) {
            Some(Crumb::Folder(path)) => actions.push(ChromeAction::Navigate(path)),
            Some(Crumb::Drop(dropped)) => actions.push(ChromeAction::Drop(dropped)),
            Some(Crumb::Edit) => actions.push(ChromeAction::EditPath),
            None => {}
        }
    }

    actions
}

enum Crumb {
    Folder(PathBuf),
    Drop(crate::dnd::Dropped),
    Edit,
}

/// Draws the trail right-aligned to its end: when it does not fit, the outer
/// folders fall off first. A click on an outer folder goes there; on the
/// current one or the empty rest, the trail turns into the path field. Under
/// the pointer the trail shows the field's outline, as a hint.
fn breadcrumbs(
    ui: &Ui,
    painter: &egui::Painter,
    palette: &Palette,
    area: Rect,
    crumbs: &[(String, PathBuf)],
) -> Option<Crumb> {
    let cy = area.center().y;
    let field = Rect::from_min_max(
        pos2(area.left() - 4.0, cy - palette.m.path_box_h * 0.5),
        pos2(area.right(), cy + palette.m.path_box_h * 0.5),
    );
    let background = ui.interact(field, Id::unique("quack-trail"), Sense::click());
    if ui.rect_contains_pointer(field) {
        painter.rect_stroke(
            field,
            CornerRadius::same(palette.m.item_radius + 2),
            Stroke::new(palette.hairline(), palette.separator),
            StrokeKind::Inside,
        );
    }
    if background.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::Text);
    }
    let mut clicked = background.clicked().then_some(Crumb::Edit);
    let sep_w = 14.0;
    let widths: Vec<f32> = crumbs
        .iter()
        .enumerate()
        .map(|(i, (label, _))| {
            let font =
                if i + 1 == crumbs.len() { palette.medium_font(13.0) } else { palette.text_font(13.0) };
            deco::line(ui, label, font, palette.text, 260.0).size().x + 16.0
        })
        .collect();
    let mut first = 0;
    let total = |from: usize| -> f32 { widths[from..].iter().sum::<f32>() + sep_w * (widths.len() - from) as f32 };
    while first + 1 < crumbs.len() && total(first) > area.width() {
        first += 1;
    }

    let carried = crate::dnd::carried(ui.ctx());
    let (pointer, released) = ui.input(|i| (i.pointer.hover_pos(), i.pointer.primary_released()));
    let mut x = area.left();
    for (i, (label, path)) in crumbs.iter().enumerate().skip(first) {
        let current = i + 1 == crumbs.len();
        if i > first {
            paint(painter, Rect::from_center_size(pos2(x + sep_w * 0.5, cy), Vec2::splat(14.0)), Icon::ChevronRight, palette.separator_strong);
            x += sep_w;
        }
        let w = widths[i].min(area.right() - x);
        if w < 24.0 {
            break;
        }
        let crumb = Rect::from_min_size(pos2(x, cy - 14.0), vec2(w, 28.0));
        let crumb_id = Id::unique((ui.ctx().viewport_id(), ("quack-crumb", i)));
        let response = ui.interact(crumb, crumb_id, Sense::click());
        if !current {
            crate::dnd::external_region(ui, crumb, path, true);
        }
        let hovered_drop = !current
            && carried.as_ref().is_some_and(|c| crate::dnd::takes(path, &c.paths))
            && crate::dnd::drop_hit(ui, crumb, pointer);
        if hovered_drop {
            crate::dnd::drop_ring(painter, palette, crumb, 7);
            if released {
                if let Some(c) = carried.as_ref() {
                    egui::DragAndDrop::clear_payload(ui.ctx());
                    clicked = Some(Crumb::Drop(crate::dnd::Dropped { paths: c.paths.clone(), target: path.clone() }));
                }
            } else if crate::dnd::spring_hover(ui, crumb_id, true, 0.6) {
                clicked = Some(Crumb::Folder(path.clone()));
            }
        } else {
            crate::dnd::spring_hover(ui, crumb_id, false, 0.6);
        }
        let hovered = response.hovered() && !current;
        if hovered && !hovered_drop {
            painter.rect_filled(crumb, CornerRadius::same(7), palette.raised);
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        } else if response.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::Text);
        }
        let (font, color) = if current {
            (palette.medium_font(13.0), palette.text)
        } else if hovered {
            (palette.text_font(13.0), palette.text)
        } else {
            (palette.text_font(13.0), palette.text_tertiary)
        };
        deco::label_in(ui, crumb.shrink2(vec2(8.0, 0.0)), label, font, color);
        if response.clicked() {
            clicked = Some(if current { Crumb::Edit } else { Crumb::Folder(path.clone()) });
        }
        x += w;
    }
    clicked
}

fn sort_control(
    ui: &Ui,
    painter: &egui::Painter,
    palette: &Palette,
    rect: Rect,
    hovered: bool,
    state: &ChromeState,
) {
    if hovered {
        painter.rect_filled(rect, CornerRadius::same(8), palette.raised);
    }
    let color = if hovered { palette.text } else { palette.text_secondary };
    let icon = if state.order == SortOrder::Ascending { Icon::SortAsc } else { Icon::SortDesc };
    paint(painter, Rect::from_center_size(pos2(rect.left() + 16.0, rect.center().y), Vec2::splat(16.0)), icon, color);
    let text_rect = Rect::from_min_max(pos2(rect.left() + 30.0, rect.top()), rect.max);
    deco::label_in(ui, text_rect, state.sort.label(), palette.medium_font(13.0), color);
}

pub const SEARCH_FIELD_SALT: &str = "quack-search-field";

pub fn search_field_id(ctx: &egui::Context) -> Id {
    Id::unique((ctx.viewport_id(), SEARCH_FIELD_SALT))
}

fn search_field(ui: &mut Ui, painter: &egui::Painter, palette: &Palette, rect: Rect, state: &mut ChromeState) {
    let id = search_field_id(ui.ctx());
    let focused = ui.memory(|m| m.has_focus(id));
    painter.rect_filled(rect, CornerRadius::same(8), palette.chrome);
    if focused {
        painter.rect_stroke(
            rect.expand(3.0),
            CornerRadius::same(10),
            Stroke::new(3.0, palette.text.gamma_multiply(0.08)),
            StrokeKind::Inside,
        );
    }
    painter.rect_stroke(
        rect,
        CornerRadius::same(8),
        Stroke::new(palette.hairline(), if focused { palette.text_tertiary } else { palette.separator }),
        StrokeKind::Inside,
    );
    paint(painter, Rect::from_center_size(pos2(rect.left() + 18.0, rect.center().y), Vec2::splat(16.0)), Icon::Search, palette.text_tertiary);

    let keycap = deco::keycap(ui, palette, pos2(rect.right() - 8.0, rect.center().y), "Ctrl F", palette.text_tertiary);
    let mut text_right = keycap.left() - 6.0;
    if !state.search.is_empty() {
        // "×" clears the query and leaves the results.
        let clear = Rect::from_center_size(pos2(keycap.left() - 14.0, rect.center().y), Vec2::splat(20.0));
        let response = ui.interact(clear, Id::unique((ui.ctx().viewport_id(), "quack-search-clear")), Sense::click());
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tr!("Clear search", "Limpar busca")));
        let color = if response.hovered() { palette.text } else { palette.text_tertiary };
        paint(painter, Rect::from_center_size(clear.center(), Vec2::splat(12.0)), Icon::Close, color);
        if response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if response.clicked() {
            state.search.clear();
        }
        text_right = clear.left() - 2.0;
    }
    let inner = Rect::from_min_max(pos2(rect.left() + 32.0, rect.top() + 1.0), pos2(text_right, rect.bottom() - 1.0));
    let response = ui.put(
        inner,
        egui::TextEdit::singleline(&mut state.search)
            .id(id)
            .hint_text(egui::RichText::new(state.search_hint.as_str()).color(palette.text_tertiary))
            .font(palette.medium_font(13.0))
            .text_color(palette.text)
            .align(egui::Align2::LEFT_CENTER)
            .frame(egui::Frame::NONE)
            .margin(egui::Margin::ZERO)
            .desired_width(inner.width()),
    );
    if state.search_focus {
        response.request_focus();
        state.search_focus = false;
    }
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TextInput, true, tr!("Search", "Buscar")));
}

fn view_switch(
    ui: &mut Ui,
    painter: &egui::Painter,
    palette: &Palette,
    seg_rect: Rect,
    state: &mut ChromeState,
    actions: &mut Vec<ChromeAction>,
) {
    painter.rect_filled(seg_rect, CornerRadius::same(9), palette.sidebar);
    painter.rect_stroke(seg_rect, CornerRadius::same(9), Stroke::new(palette.hairline(), palette.separator), StrokeKind::Inside);
    for (i, mode) in state.views.iter().enumerate() {
        let seg = Rect::from_min_size(
            pos2(seg_rect.left() + 3.0 + i as f32 * 34.0, seg_rect.top() + 3.0),
            vec2(32.0, seg_rect.height() - 6.0),
        );
        let active = *mode == state.view;
        let response = ui.interact(seg, Id::unique(("quack-view", i)), Sense::click());
        let mode_label = match mode {
            ViewMode::Columns => tr!("Column view", "Vista em colunas"),
            ViewMode::List => tr!("List view", "Vista em lista"),
            ViewMode::Icons => tr!("Icon view", "Vista em ícones"),
            ViewMode::Gallery => tr!("Gallery view", "Vista em galeria"),
        };
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, mode_label));
        if active {
            let shadow = egui::epaint::Shadow {
                offset: [0, 1],
                blur: 2,
                spread: 0,
                color: egui::Color32::from_black_alpha(if palette.dark { 115 } else { 20 }),
            };
            painter.add(shadow.as_shape(seg, CornerRadius::same(7)));
            painter.rect_filled(seg, CornerRadius::same(7), palette.raised);
        }
        let icon_color = if active || response.hovered() { palette.text } else { palette.text_tertiary };
        paint(painter, Rect::from_center_size(seg.center(), Vec2::splat(16.0)), mode.icon(), icon_color);
        if response.clicked() {
            actions.push(ChromeAction::SetView(*mode));
        }
    }
}


/// Invisible 6px bands on every edge (12px squares at the corners) that start
/// a compositor resize the moment the button goes down there, as native
/// windows do. The bands are also widgets that sense clicks and drags, so the
/// press usually stays theirs instead of reaching a row or button beneath.
pub fn resize_borders(ctx: &egui::Context, screen: Rect) {
    const EDGE: f32 = 6.0;
    const CORNER: f32 = EDGE * 2.0;
    let (whole, pressed, origin) = ctx.input(|i| {
        let whole = i.viewport().maximized.unwrap_or(false) || i.viewport().fullscreen.unwrap_or(false);
        (whole, i.pointer.primary_pressed(), i.pointer.press_origin())
    });
    if whole {
        return;
    }
    if let Some((direction, _)) = origin.filter(|_| pressed).and_then(|pos| resize_edge(screen, pos)) {
        ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(direction));
    }
    let (l, r, t, b) = (screen.left(), screen.right(), screen.top(), screen.bottom());
    let bands = [
        Rect::from_min_max(pos2(l, t), pos2(r, t + EDGE)),
        Rect::from_min_max(pos2(l, b - EDGE), pos2(r, b)),
        Rect::from_min_max(pos2(l, t), pos2(l + EDGE, b)),
        Rect::from_min_max(pos2(r - EDGE, t), pos2(r, b)),
        Rect::from_min_max(pos2(l, t), pos2(l + CORNER, t + CORNER)),
        Rect::from_min_max(pos2(r - CORNER, t), pos2(r, t + CORNER)),
        Rect::from_min_max(pos2(l, b - CORNER), pos2(l + CORNER, b)),
        Rect::from_min_max(pos2(r - CORNER, b - CORNER), pos2(r, b)),
    ];
    egui::Area::new(Id::unique("quack-resize-borders"))
        .fixed_pos(Pos2::ZERO)
        .order(egui::Order::Foreground)
        .constrain(false)
        .show(ctx, |ui| {
            for (i, rect) in bands.into_iter().enumerate() {
                let response = ui.interact(rect, Id::unique(("quack-resize", i)), Sense::click_and_drag());
                if let Some((_, cursor)) = response.hover_pos().and_then(|pos| resize_edge(screen, pos)) {
                    ui.ctx().set_cursor_icon(cursor);
                }
            }
        });
}

/// Which edge or corner of the window `pos` grabs, if any.
pub fn resize_edge(screen: Rect, pos: Pos2) -> Option<(egui::ResizeDirection, CursorIcon)> {
    use egui::ResizeDirection as D;
    const EDGE: f32 = 6.0;
    const CORNER: f32 = EDGE * 2.0;
    if !screen.contains(pos) {
        return None;
    }
    let near = |edge: f32, at: f32, band: f32| (at - edge).abs() <= band;
    let (west, east) = (near(screen.left(), pos.x, CORNER), near(screen.right(), pos.x, CORNER));
    let (north, south) = (near(screen.top(), pos.y, CORNER), near(screen.bottom(), pos.y, CORNER));
    let corner = match (north, south, west, east) {
        (true, _, true, _) => Some((D::NorthWest, CursorIcon::ResizeNwSe)),
        (true, _, _, true) => Some((D::NorthEast, CursorIcon::ResizeNeSw)),
        (_, true, true, _) => Some((D::SouthWest, CursorIcon::ResizeNeSw)),
        (_, true, _, true) => Some((D::SouthEast, CursorIcon::ResizeNwSe)),
        _ => None,
    };
    corner.or_else(|| {
        if near(screen.top(), pos.y, EDGE) {
            Some((D::North, CursorIcon::ResizeVertical))
        } else if near(screen.bottom(), pos.y, EDGE) {
            Some((D::South, CursorIcon::ResizeVertical))
        } else if near(screen.left(), pos.x, EDGE) {
            Some((D::West, CursorIcon::ResizeHorizontal))
        } else if near(screen.right(), pos.x, EDGE) {
            Some((D::East, CursorIcon::ResizeHorizontal))
        } else {
            None
        }
    })
}

/// Draws the window border/rounded outline on top of the content.
pub fn window_outline(ctx: &egui::Context, palette: &Palette) {
    let screen = ctx.content_rect();
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        Id::unique("quack-outline"),
    ));
    painter.rect_stroke(
        screen.shrink(0.5),
        CornerRadius::same(palette.m.window_radius),
        Stroke::new(palette.hairline(), palette.window_border),
        StrokeKind::Inside,
    );

}


#[cfg(test)]
mod tests {
    use super::*;
    use egui::ResizeDirection as D;

    #[test]
    fn every_edge_and_corner_grabs_and_the_middle_does_not() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 600.0));
        let at = |x, y| resize_edge(screen, pos2(x, y)).map(|(d, _)| d);
        assert_eq!(at(998.0, 300.0), Some(D::East));
        assert_eq!(at(2.0, 300.0), Some(D::West));
        assert_eq!(at(500.0, 1.0), Some(D::North));
        assert_eq!(at(500.0, 597.0), Some(D::South));
        assert_eq!(at(995.0, 595.0), Some(D::SouthEast));
        assert_eq!(at(3.0, 590.0), Some(D::SouthWest));
        assert_eq!(at(990.0, 4.0), Some(D::NorthEast));
        assert_eq!(at(10.0, 10.0), Some(D::NorthWest));
        assert_eq!(at(500.0, 300.0), None);
        assert_eq!(at(990.0, 300.0), None);
        assert_eq!(at(1200.0, 300.0), None);
    }
}
