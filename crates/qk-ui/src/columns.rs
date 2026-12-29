//! Finder column view (Miller columns) plus the metadata pane on the right.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use egui::{
    Align, Align2, CornerRadius, CursorIcon, Id, Layout, Rect, Sense, Ui, Vec2, pos2, vec2,
};

use qk_core::date_labels::DisplayDay;
use qk_core::group::GroupBy;
use qk_core::Entry;

use crate::art;
use crate::deco;
use crate::marquee::{self, Viewport};
use crate::icons::{Icon, paint};
use crate::menu::{self, MenuAction};
use crate::rename::{self, InlineEdit};
use crate::theme::Palette;

static NEXT_GEN: AtomicU64 = AtomicU64::new(1);

/// Generation tag for listing requests: stale replies are dropped by the app.
pub fn allocate_gen() -> u64 {
    NEXT_GEN.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Debug)]
pub enum ColumnLoad {
    /// Created, no request sent yet.
    Pending,
    /// Request sent, waiting for the worker.
    Loading,
    Ready(Arc<Vec<Entry>>),
    Error(String),
    /// Reading was refused; the owner's login name when known.
    Denied { owner: Option<String> },
}

pub type Grouping = (GroupBy, Option<DisplayDay>);

pub struct Column {
    pub dir: PathBuf,
    pub gen: u64,
    pub load: ColumnLoad,
    pub selected: Option<usize>,
    /// Child to select once the listing arrives: the next folder on the path.
    pub want: Option<std::ffi::OsString>,
    /// Dragged to this width for as long as it is open; `None` shares.
    pub width: Option<f32>,
    /// Asked to list again while its rows stay on screen (see [`Column::refresh`]).
    pub stale: bool,
    /// That listing was sent and has not arrived.
    pub refreshing: bool,
    /// How its rows are gathered, and on which day if by date.
    pub grouping: Grouping,
    /// The same for the listing asked last.
    pub asked: Grouping,
    /// The folder changed again after its listing may have read it.
    again: bool,
    /// Names this column from its opening on (a reload changes `gen`, not
    /// this): it slides in once.
    born: u64,
}

impl Column {
    pub fn new(dir: PathBuf) -> Self {
        let gen = allocate_gen();
        Self { dir, gen, load: ColumnLoad::Pending, selected: None, want: None, width: None, stale: false, refreshing: false, again: false, born: gen, grouping: Default::default(), asked: Default::default() }
    }

    /// Stores a finished listing and resolves the pending selection.
    pub fn set_entries(&mut self, entries: Arc<Vec<Entry>>) {
        if let Some(want) = self.want.take() {
            // After a refresh, a selected file that went away is not replaced
            // by whatever now sits at its place.
            let keep = if self.refreshing { None } else { self.selected };
            self.selected = entries.iter().position(|entry| *entry.name == *want).or(keep);
        }
        // A file removed from under the cursor leaves it on its neighbour.
        self.selected = self.selected.and_then(|i| entries.len().checked_sub(1).map(|last| i.min(last)));
        self.load = ColumnLoad::Ready(entries);
        self.grouping = self.asked;
    }

    /// Lists the folder again because it changed on disk: the rows stay on
    /// screen until the new listing replaces them, and the selected row is
    /// found again by name. One listing at a time: a change while one is out
    /// lists once more when it lands, so a file being written never starves it.
    pub fn refresh(&mut self) {
        if matches!(self.load, ColumnLoad::Pending) || self.stale {
            return;
        }
        if matches!(self.load, ColumnLoad::Loading) || self.refreshing {
            self.again = true;
            return;
        }
        if self.want.is_none() {
            self.want = self.selected_entry().map(|entry| entry.name.to_os_string());
        }
        self.gen = allocate_gen();
        self.stale = true;
    }

    /// Whether a listing must be sent now; marks it sent.
    pub fn take_request(&mut self) -> bool {
        if matches!(self.load, ColumnLoad::Pending) {
            self.load = ColumnLoad::Loading;
            self.stale = false;
            true
        } else if std::mem::take(&mut self.stale) {
            self.refreshing = true;
            true
        } else {
            false
        }
    }

    /// Its listing arrived (entries, error or denial): true when the folder
    /// changed meanwhile and must be listed again.
    pub fn landed(&mut self) -> bool {
        self.refreshing = false;
        std::mem::take(&mut self.again)
    }

    pub fn entries(&self) -> Option<&Arc<Vec<Entry>>> {
        match &self.load {
            ColumnLoad::Ready(entries) => Some(entries),
            _ => None,
        }
    }

    pub fn selected_entry(&self) -> Option<&Entry> {
        let entries = self.entries()?;
        self.selected.and_then(|index| entries.get(index))
    }
}

/// Columns opened at once when navigating straight into a deep folder.
const MAX_PATH_COLUMNS: usize = 6;

pub struct ColumnsState {
    pub stack: Vec<Column>,
    pub show_hidden: bool,
    /// User navigation is independent of listing reload generations.
    navigation_id: u64,
    /// Bumped only when a folder is opened outright, not walked into by columns.
    opened: u64,
}

/// Labels for the context menus: sort, view, hidden files, paste.
pub type ColumnsOptions = menu::MenuContext;

/// How many columns share the width: at most `most`, never thinner than `least_w`.
#[derive(Clone, Copy, Debug)]
pub struct ColumnsFit {
    pub most: usize,
    pub least_w: f32,
}

impl ColumnsFit {
    /// Columns that fit across `width`.
    pub fn count(self, width: f32) -> usize {
        ((width / self.least_w).floor() as usize).clamp(1, self.most.max(1))
    }
}

/// The widths of the columns on screen across `total`. A column dragged to a
/// width keeps it; the others, and always the last (the one being worked
/// in), share the rest, never under `least`. Dragged widths give way when
/// they would push the last column off the screen.
pub fn layout_widths(dragged: &[Option<f32>], total: f32, least: f32) -> Vec<f32> {
    let n = dragged.len();
    let fixed = |i: usize| if i + 1 == n { None } else { dragged[i] };
    let free = (0..n).filter(|&i| fixed(i).is_none()).count().max(1) as f32;
    let fixed_sum: f32 = (0..n).filter_map(fixed).sum();
    let room = (total - free * least).max(0.0);
    let shrink = if fixed_sum > room && fixed_sum > 0.0 { room / fixed_sum } else { 1.0 };
    let fixed_w = |w: f32| (w * shrink).max(least.min(w));
    let used: f32 = (0..n).filter_map(fixed).map(fixed_w).sum();
    let share = ((total - used) / free).max(least);
    (0..n).map(|i| fixed(i).map_or(share, fixed_w)).collect()
}

impl ColumnsState {
    pub fn new(root: PathBuf, show_hidden: bool) -> Self {
        Self { stack: vec![Column::new(root)], show_hidden, navigation_id: 0, opened: 0 }
    }

    pub fn navigation_id(&self) -> u64 {
        self.navigation_id
    }

    /// Changes each time a folder is opened (sidebar, path, history), not
    /// when the columns step in or out.
    pub fn opened_id(&self) -> u64 {
        self.opened
    }

    /// Focuses a column, closing its descendants. Only a stack that actually
    /// shrinks counts as navigation, so selecting in the last column keeps a
    /// pending open alive.
    pub fn truncate_after(&mut self, index: usize) {
        if self.stack.len() > index + 1 {
            self.navigation_id = self.navigation_id.wrapping_add(1);
            self.stack.truncate(index + 1);
        }
    }

    /// Leaves the last column (Left or parent with ancestors on screen).
    pub fn collapse(&mut self) -> bool {
        if self.stack.len() <= 1 { return false; }
        self.truncate_after(self.stack.len() - 2);
        true
    }

    pub fn focus_path(&self) -> &Path {
        self.stack.last().map_or(Path::new(""), |c| c.dir.as_path())
    }

    pub fn focus_dir(&self) -> PathBuf {
        self.focus_path().to_path_buf()
    }

    pub fn navigate(&mut self, dir: PathBuf) {
        self.navigate_from(None, dir);
    }

    /// Opens `dir` with one column per folder from `root` down, each ancestor
    /// selecting the next step, the way the path reads in the breadcrumbs.
    pub fn navigate_from(&mut self, root: Option<&Path>, dir: PathBuf) {
        self.navigation_id = self.navigation_id.wrapping_add(1);
        self.opened = self.opened.wrapping_add(1);
        self.stack.clear();
        let Some(rest) = root.and_then(|root| dir.strip_prefix(root).ok().map(|rest| (root, rest))) else {
            self.stack.push(Column::new(dir));
            return;
        };
        let (root, rest) = rest;
        let mut current = root.to_path_buf();
        for part in rest.components() {
            let mut column = Column::new(current.clone());
            column.want = Some(part.as_os_str().to_os_string());
            self.stack.push(column);
            current.push(part);
        }
        self.stack.push(Column::new(dir));
        // Deep paths keep only the last few columns.
        let excess = self.stack.len().saturating_sub(MAX_PATH_COLUMNS);
        self.stack.drain(..excess);
    }

    pub fn go_parent(&mut self) -> bool {
        let Some(parent) = self.stack.last().and_then(|c| c.dir.parent()) else {
            return false;
        };
        let parent = parent.to_path_buf();
        self.navigate(parent);
        true
    }

    pub fn selection(&self) -> Option<PathBuf> {
        self.stack.last().and_then(|c| c.selected_entry()).map(|e| e.path.clone())
    }

    pub fn selected_paths(&self) -> Vec<PathBuf> {
        self.selection().into_iter().collect()
    }

    pub fn selected_entry(&self) -> Option<&Entry> {
        self.stack.last().and_then(|c| c.selected_entry())
    }

    pub fn focus_count(&self) -> usize {
        self.stack.last().and_then(|c| c.entries()).map(|e| e.len()).unwrap_or(0)
    }

    /// Moves the selection up/down inside the focused column. Returns true when
    /// the selection changed.
    pub fn move_selection(&mut self, delta: i64) -> bool {
        let Some(column) = self.stack.last_mut() else { return false };
        let Some(entries) = column.entries().cloned() else { return false };
        if entries.is_empty() {
            return false;
        }
        let last = entries.len() as i64 - 1;
        let next = match column.selected {
            None => 0,
            Some(current) => (current as i64 + delta).clamp(0, last),
        };
        if column.selected == Some(next as usize) {
            return false;
        }
        column.selected = Some(next as usize);
        true
    }

    /// Expands the selected directory into a new column (the → key).
    pub fn expand_selection(&mut self) -> Option<PathBuf> {
        let column = self.stack.last()?;
        let entry = column.selected_entry()?;
        if !entry.is_dir() {
            return None;
        }
        let dir = entry.path.clone();
        if self.stack.last().map(|c| c.dir == dir).unwrap_or(false) {
            return None;
        }
        self.navigation_id = self.navigation_id.wrapping_add(1);
        self.stack.push(Column::new(dir.clone()));
        Some(dir)
    }

    /// After column `index` listed again, the columns right of it go when they
    /// no longer follow its selection (the folder they show was removed).
    pub fn drop_orphans(&mut self, index: usize) {
        let Some(next) = self.stack.get(index + 1) else { return };
        let column = &self.stack[index];
        if column.entries().is_some() && column.selected_entry().map(|e| &e.path) != Some(&next.dir) {
            self.truncate_after(index);
        }
    }

    /// Re-requests every column (after changing sorting or hidden files, or
    /// after an operation). Each finds its selected item again by name: what
    /// came or went above it meanwhile never moves the selection to a
    /// neighbour, nor closes the column that follows it.
    pub fn reload_all(&mut self) {
        for column in &mut self.stack {
            if column.want.is_none() {
                column.want = column.selected_entry().map(|entry| entry.name.to_os_string());
            }
            column.gen = allocate_gen();
            column.load = ColumnLoad::Pending;
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ColumnsAction {
    OpenDir(PathBuf),
    OpenFile(PathBuf),
    SelectionChanged(Option<PathBuf>),
    RowMenu { action: MenuAction, path: PathBuf },
    BackgroundMenu(MenuAction),
    /// Ctrl or Shift click on a row of what is now the focused column: the
    /// app adds it to (or extends) the selection; nothing expands.
    Mark { row: usize, toggle: bool, extend: bool },
    /// Items let go on a folder.
    Drop(crate::dnd::Dropped),
    /// The wheel button on a folder: a new tab behind this one.
    OpenInBackground(PathBuf),
    /// The selection rectangle in `column`, now the focused one: the rows it
    /// touches this frame.
    Marquee { column: usize, items: BTreeSet<usize>, started: bool },
    /// A column's foot was dragged (`None`: double clicked back). With Alt
    /// it sets the least width of every column instead.
    ResizeColumn { index: usize, width: Option<f32>, all: bool },
}

enum RowEvent {
    Click { column: usize, row: usize, double: bool },
    SpringOpen { column: usize, row: usize },
    RightClick { column: usize, row: usize },
    Middle { column: usize, row: usize },
    Menu { column: usize, row: usize, action: MenuAction },
    Drop(crate::dnd::Dropped),
}

/// How long a new column takes to arrive, and how far it travels.
const COLUMN_SECS: f32 = 0.16;
const COLUMN_SLIDE: f32 = 18.0;

/// 0 to 1 since the column `born` was first drawn, eased out; 1 at once
/// under Reduce motion.
fn arrival(ui: &Ui, born: u64) -> f32 {
    if ui.style().animation_time == 0.0 {
        return 1.0;
    }
    let id = Id::unique(("quack-column-born", born));
    let now = ui.input(|i| i.time);
    let first = ui.data_mut(|d| *d.get_temp_mut_or_insert_with(id, || now));
    let t = ((now - first) as f32 / COLUMN_SECS).clamp(0.0, 1.0);
    if t < 1.0 {
        ui.ctx().request_repaint();
    }
    egui::emath::easing::cubic_out(t)
}

pub fn show(
    ui: &mut Ui,
    palette: &Palette,
    state: &mut ColumnsState,
    marked: &BTreeSet<usize>,
    options: ColumnsOptions,
    fit: ColumnsFit,
    mut edit: Option<&mut InlineEdit>,
) -> Vec<ColumnsAction> {
    let mut actions = Vec::new();
    let avail = ui.available_rect_before_wrap();
    if avail.width() < 40.0 || avail.height() < 40.0 {
        return actions;
    }

    // Background gets the empty-space menu. Created before the columns, so rows
    // and the pane win hit-testing.
    let mut background_action = None;
    let background = ui.interact(avail, ui.scope_id().with("quack-background"), Sense::click_and_drag());
    background.context_menu(|ui| {
        background_action =
            menu::background_menu(ui, palette, options);
    });
    if let Some(action) = background_action {
        actions.push(ColumnsAction::BackgroundMenu(action));
    }

    // The columns share the width evenly, like the Finder's; a narrow window
    // shows fewer, never thinner than the least width.
    let max_columns = fit.count(avail.width());
    let first = state.stack.len().saturating_sub(max_columns);
    // Fewer columns than fit leave the rest of the width empty: the slots
    // after the open ones are laid out too, then dropped.
    let open = state.stack.len() - first;
    let mut dragged: Vec<Option<f32>> = state.stack[first..].iter().map(|c| c.width).collect();
    dragged.resize(max_columns.max(open), None);
    let mut widths = layout_widths(&dragged, avail.width(), fit.least_w.min(avail.width() / max_columns as f32));
    widths.truncate(open);
    let lefts: Vec<f32> =
        widths.iter().scan(avail.left(), |x, w| { let left = *x; *x += w; Some(left) }).collect();

    let mut events: Vec<RowEvent> = Vec::new();

    // The band belongs to the column its drag began in.
    let scope = ui.scope_id();
    let band_id = scope.with("quack-marquee-columns");
    if background.drag_started_by(egui::PointerButton::Primary) || background.clicked() {
        if let Some(press) = ui.input(|i| i.pointer.press_origin()) {
            let at = first + lefts.iter().rposition(|&left| left <= press.x).unwrap_or(0);
            ui.data_mut(|d| d.insert_temp(band_id.with("column"), at.min(state.stack.len().saturating_sub(1))));
        }
    }
    let band_column: Option<usize> = ui.data(|d| d.get_temp(band_id.with("column")));
    let band_scroll = marquee::take_scroll(ui, band_id).map(|o| o.y);
    let mut viewports: Vec<(usize, Viewport)> = Vec::new();

    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
        for index in first..state.stack.len() {
            let column = &state.stack[index];
            let focused = index + 1 == state.stack.len();
            let column_w = widths[index - first];
            ui.allocate_ui_with_layout(vec2(column_w, avail.height()), Layout::top_down(Align::Min), |ui| {
                ui.set_width(column_w);
                let marked = if focused { Some(marked) } else { None };
                let edit = edit.as_deref_mut().filter(|e| e.path.parent() == Some(column.dir.as_path()));
                let scroll_to = band_scroll.filter(|_| band_column == Some(index));
                let look = ColumnLook { index, focused, marked, edit, scroll_to };
                // A column just opened slides in from the right and fades up;
                // only what is drawn moves, the clicks land where it ends.
                let t = if index == 0 { 1.0 } else { arrival(ui, column.born) };
                let view = if t < 1.0 {
                    ui.multiply_opacity(t);
                    let shift = egui::emath::TSTransform::from_translation(vec2((1.0 - t) * COLUMN_SLIDE, 0.0));
                    ui.with_visual_transform(shift, |ui| column_ui(ui, palette, column, look, options, &mut events)).inner
                } else {
                    column_ui(ui, palette, column, look, options, &mut events)
                };
                viewports.push((index, view));
            });
        }
    });

    // A grip at the foot of each divider, made after the columns so it wins.
    // With Alt the drag sets the least width of all columns, once let go:
    // until then a line shows where it lands and nothing moves.
    let alt = ui.input(|i| i.modifiers.alt);
    let foot = palette.m.grip_foot;
    for (slot, (&left, &w)) in lefts.iter().zip(&widths).enumerate().take(widths.len().saturating_sub(1)) {
        let index = first + slot;
        let x = left + w;
        let rect = Rect::from_min_max(pos2(x - foot.x * 0.5, avail.bottom() - foot.y), pos2(x + foot.x * 0.5, avail.bottom()));
        let grip = crate::grip::handle(ui, scope.with(("quack-column-grip", index)), rect);
        let tone = if grip.hovered() || grip.dragged() { palette.text_secondary } else { palette.text_tertiary };
        let inset = foot.y / 4.0;
        for dx in [-2.0, 2.0] {
            ui.painter().vline(x + dx, egui::Rangef::new(rect.top() + inset, rect.bottom() - inset), egui::Stroke::new(palette.hairline(), tone));
        }
        let pointer = ui.input(|i| i.pointer.latest_pos());
        if grip.double_clicked() {
            actions.push(ColumnsAction::ResizeColumn { index, width: None, all: alt });
        } else if alt && (grip.dragged() || grip.drag_stopped()) {
            let Some(at) = pointer else { continue };
            if grip.drag_stopped() {
                actions.push(ColumnsAction::ResizeColumn { index, width: Some(at.x - left), all: true });
            } else {
                ui.painter().vline(at.x, avail.y_range(), egui::Stroke::new(palette.hairline(), palette.text_tertiary));
            }
        } else if let Some(at) = grip.interact_pointer_pos().filter(|_| grip.dragged()) {
            // A column alone keeps the least width.
            let width = (at.x - left).max(fit.least_w.min(w));
            actions.push(ColumnsAction::ResizeColumn { index, width: Some(width), all: false });
        }
    }

    if let Some(column) = band_column.filter(|&c| c < state.stack.len()) {
        if let Some(&(_, view)) = viewports.iter().find(|(i, _)| *i == column) {
            let count = state.stack[column].entries().map_or(0, |e| e.len());
            let h = palette.m.column_item_h;
            if let Some(band) = marquee::track(ui, palette, band_id, &background, view, |r| marquee::rows(r, 0.0, h, count)) {
                // The band's column takes the focus: the columns after it close.
                if band.started && column + 1 < state.stack.len() {
                    state.truncate_after(column);
                    if let Some(c) = state.stack.get_mut(column) {
                        c.selected = None;
                    }
                }
                actions.push(ColumnsAction::Marquee { column, items: band.items, started: band.started });
            }
        }
    }

    let modifiers = ui.input(|i| i.modifiers);
    let toggle = modifiers.command || modifiers.ctrl;
    for event in events {
        match event {
            RowEvent::Click { column, row, double: false } if toggle || modifiers.shift => {
                if column < state.stack.len() {
                    state.truncate_after(column);
                    actions.push(ColumnsAction::Mark { row, toggle, extend: modifiers.shift });
                }
            }
            // Its first click already marked; a double click with Ctrl or Shift never opens.
            RowEvent::Click { double: true, .. } if toggle || modifiers.shift => {}
            RowEvent::Click { column, row, double } => {
                apply_click(state, column, row, double, &mut actions);
            }
            RowEvent::SpringOpen { column, row } => {
                apply_click(state, column, row, false, &mut actions);
            }
            RowEvent::RightClick { column, row } => {
                // On a marked row the menu acts on the whole selection.
                if column + 1 == state.stack.len() && marked.contains(&row) {
                    continue;
                }
                // Right click selects without expanding, like the Finder.
                if let Some(column_state) = state.stack.get_mut(column) {
                    column_state.selected = Some(row);
                    state.truncate_after(column);
                }
                if let Some(path) = state
                    .stack
                    .get(column)
                    .and_then(|c| c.entries().and_then(|entries| entries.get(row)))
                    .map(|entry| entry.path.clone())
                {
                    actions.push(ColumnsAction::SelectionChanged(Some(path)));
                }
            }
            RowEvent::Drop(dropped) => actions.push(ColumnsAction::Drop(dropped)),
            // Nothing here changes: the folder only opens in its own tab.
            RowEvent::Middle { column, row } => {
                let entry = state.stack.get(column).and_then(|c| c.entries().and_then(|entries| entries.get(row)));
                if let Some(entry) = entry.filter(|e| e.is_dir()) {
                    actions.push(ColumnsAction::OpenInBackground(entry.path.clone()));
                }
            }
            RowEvent::Menu { column, row, action } => {
                if let Some(path) = state
                    .stack
                    .get(column)
                    .and_then(|c| c.entries().and_then(|entries| entries.get(row)))
                    .map(|entry| entry.path.clone())
                {
                    actions.push(ColumnsAction::RowMenu { action, path });
                }
            }
        }
    }

    actions
}

fn apply_click(
    state: &mut ColumnsState,
    column_index: usize,
    row_index: usize,
    double: bool,
    actions: &mut Vec<ColumnsAction>,
) {
    let Some(entry) = state
        .stack
        .get(column_index)
        .and_then(|c| c.entries().and_then(|entries| entries.get(row_index)).cloned())
    else {
        return;
    };

    state.truncate_after(column_index);
    if let Some(column) = state.stack.get_mut(column_index) {
        column.selected = Some(row_index);
    }

    if entry.is_dir() {
        let dir = entry.path.clone();
        state.navigation_id = state.navigation_id.wrapping_add(1);
        state.stack.push(Column::new(dir.clone()));
        actions.push(ColumnsAction::OpenDir(dir));
        actions.push(ColumnsAction::SelectionChanged(Some(entry.path)));
    } else {
        if double {
            actions.push(ColumnsAction::OpenFile(entry.path.clone()));
        }
        actions.push(ColumnsAction::SelectionChanged(Some(entry.path)));
    }
}

/// How one column is drawn: its place, whether it has the focus, its marked
/// rows and the name field when one of its rows is being renamed.
struct ColumnLook<'a> {
    index: usize,
    focused: bool,
    marked: Option<&'a BTreeSet<usize>>,
    edit: Option<&'a mut InlineEdit>,
    /// Where the selection rectangle scrolls this column to.
    scroll_to: Option<f32>,
}

fn column_ui(
    ui: &mut Ui,
    palette: &Palette,
    column: &Column,
    look: ColumnLook<'_>,
    options: ColumnsOptions,
    events: &mut Vec<RowEvent>,
) -> Viewport {
    let ColumnLook { index, focused, marked, mut edit, scroll_to } = look;
    let rect = ui.max_rect();
    crate::dnd::external_region(ui, rect, &column.dir, false);
    let painter = ui.painter();

    // Columns on the path are a step darker; the focused one sits on the content.
    if !focused {
        painter.rect_filled(rect, CornerRadius::ZERO, palette.sidebar);
    }
    deco::column_divider(painter, rect, palette);

    let (header, _) =
        ui.allocate_exact_size(vec2(ui.available_width(), palette.m.column_header_h), Sense::hover());
    let count = column.entries().map(|entries| entries.len());
    column_header(
        ui,
        palette,
        header,
        HeaderArgs { dir: &column.dir, count },
    );

    // Below the header, for a band over a column with no rows to scroll.
    let still = Viewport { rect: ui.available_rect_before_wrap(), offset: Vec2::ZERO };
    match &column.load {
        ColumnLoad::Pending | ColumnLoad::Loading => {
            ui.painter().text(
                ui.available_rect_before_wrap().center(),
                Align2::CENTER_CENTER,
                "…",
                palette.text_font(13.0),
                palette.text_tertiary,
            );
        }
        ColumnLoad::Error(message) => {
            deco::notice(ui, ui.available_rect_before_wrap(), palette, message);
        }
        ColumnLoad::Denied { .. } => {
            let rect = ui.available_rect_before_wrap();
            deco::empty_state(ui, rect, palette, Some(crate::icons::Icon::Lock), tr!("No permission", "Sem permissão"), "");
        }
        ColumnLoad::Ready(entries) => {
            if entries.is_empty() {
                deco::empty_state(ui, ui.available_rect_before_wrap(), palette, None, tr!("Empty folder", "Pasta vazia"), "");
                return still;
            }

            let entries = entries.clone();
            let selected = column.selected;

            let scope = ui.scope_id();
            let mut scroll = egui::ScrollArea::vertical().id_salt(scope.with(("quack-column", column.born))).auto_shrink([false, false]);
            let follow_id = scope.with(("quack-follow-column", &column.dir));
            let rows = crate::follow::Rows { row_h: palette.m.column_item_h, view_h: ui.available_height() };
            if let Some(row) = crate::views::edit_target(edit.as_deref_mut(), &entries) {
                let offset = row as f32 * palette.m.column_item_h - ui.available_height() * 0.4;
                scroll = scroll.vertical_scroll_offset(offset.max(0.0));
            } else if let Some(offset) = scroll_to {
                scroll = scroll.vertical_scroll_offset(offset);
            } else if let Some(offset) = crate::follow::offset(ui, follow_id, selected.map(|index| index as f32 * palette.m.column_item_h), rows) {
                scroll = scroll.vertical_scroll_offset(offset);
            }
            // Only the focused column's marks travel together.
            let none = BTreeSet::new();
            let carry = marked.unwrap_or(&none);
            let shown = scroll.show_rows(ui, palette.m.column_item_h, entries.len(), |ui, range| {
                    for row_index in range {
                        let is_selected = Some(row_index) == selected
                            || marked.is_some_and(|marked| marked.contains(&row_index));
                        let editing = edit.as_deref_mut().filter(|e| e.path == entries[row_index].path);
                        let at = RowAt { entries: &entries, carry, column: index, row: row_index };
                        row(ui, palette, at, is_selected, editing, options, events);
                    }
                });
            crate::follow::store(ui, follow_id, shown.state.clamped_offset().y);
            return Viewport { rect: shown.inner_rect, offset: shown.state.clamped_offset() };
        }
    }
    still
}

/// Column header: the folder name and its item count.
struct HeaderArgs<'a> {
    dir: &'a Path,
    count: Option<usize>,
}

fn column_header(ui: &mut Ui, palette: &Palette, header: Rect, args: HeaderArgs) {
    let HeaderArgs { dir, count } = args;
    let label_text = dir_label(dir);
    let inner = header.shrink2(vec2(16.0, 0.0));
    let count_left = if let Some(count) = count {
        let count_text = count.to_string();
        let galley = deco::line(ui, &count_text, palette.text_font(11.5), palette.text_tertiary, inner.width());
        let width = galley.size().x;
        let pos = pos2(inner.right() - width, inner.center().y - galley.size().y * 0.5);
        ui.painter().galley(pos, galley, palette.text_tertiary);
        inner.right() - width - 8.0
    } else {
        inner.right()
    };
    let name_rect = Rect::from_min_max(inner.min, pos2(count_left.max(inner.left() + 1.0), inner.bottom()));
    let (_, truncated) = deco::label_middle_in(ui, name_rect, &label_text, palette.label_font(), palette.text_tertiary);
    if truncated {
        let resp = ui.interact(name_rect, ui.scope_id().with(("quack-col-head", dir)), Sense::hover());
        resp.on_hover_text(label_text);
    }
}

/// Where a row sits: its column's items, the marked ones a drag carries,
/// and its place.
struct RowAt<'a> {
    entries: &'a [Entry],
    carry: &'a BTreeSet<usize>,
    column: usize,
    row: usize,
}

fn row(
    ui: &mut Ui,
    palette: &Palette,
    at: RowAt<'_>,
    selected: bool,
    edit: Option<&mut InlineEdit>,
    options: ColumnsOptions,
    events: &mut Vec<RowEvent>,
) {
    let RowAt { entries, carry, column: column_index, row: row_index } = at;
    let entry = &entries[row_index];
    let (full, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), palette.m.column_item_h), Sense::click_and_drag());
    let rect = full.shrink2(vec2(palette.m.selection_inset, 0.0));
    let drag = crate::dnd::item(ui, palette, &response, entries, carry, row_index);
    if let Some(dropped) = drag.dropped.clone() {
        events.push(RowEvent::Drop(dropped));
    }
    let painter = ui.painter().clone();
    let painter = &painter;

    let hover_id = ui.scope_id().with(("quack-hover", &entry.path));
    deco::row_bg(ui, painter, rect, palette, selected, (hover_id, response.hovered()));
    drag.ring(painter, palette, rect, palette.m.item_radius);

    let s = palette.m.item;
    let icon_side = (18.0 * s).min((palette.m.column_item_h - 6.0).max(12.0));
    let art_rect = Rect::from_center_size(pos2(rect.left() + 8.0 + icon_side * 0.5, rect.center().y), Vec2::splat(icon_side));
    drag.faint(ui, |ui| {
        art::paint_entry(ui.painter(), art_rect, entry);
        if entry.link_target.is_some() {
            deco::link_badge(ui.painter(), palette, art_rect);
        }
    });

    let text_color = deco::row_text(palette, selected);
    let text_x = art_rect.right() + 8.0;
    let arrow_w = if entry.is_dir() { 22.0 } else { 8.0 };
    let tag_colors = deco::tag_colors(ui.ctx(), &entry.tags);
    let mut dots_left = deco::tag_dots(painter, palette, pos2(rect.right() - arrow_w, rect.center().y), &tag_colors);
    if let Some(symbol) = crate::git_badges::get(ui.ctx(), &entry.path) {
        let badge = crate::git_badges::paint(painter, palette, pos2(dots_left - 2.0, rect.center().y), symbol);
        dots_left = badge.left() - 4.0;
    }
    if entry.kind == qk_core::EntryKind::Symlink && entry.link_target.is_some() {
        let bw = 78.0;
        let b_rect = Rect::from_min_size(pos2(dots_left - bw - 2.0, rect.center().y - 8.5), vec2(bw, 17.0));
        if b_rect.left() > text_x + 60.0 {
            painter.rect_filled(b_rect, CornerRadius::same(4), palette.raised);
            painter.rect_stroke(b_rect, CornerRadius::same(4), egui::Stroke::new(palette.hairline(), palette.separator_strong), egui::StrokeKind::Inside);
            deco::label_center(ui, b_rect, tr!("broken link", "link quebrado"), palette.text_font(10.0), palette.text_secondary);
            dots_left = b_rect.left() - 4.0;
        }
    }
    let name_rect = Rect::from_min_max(pos2(text_x, rect.top()), pos2((dots_left - 6.0).max(text_x + 1.0), rect.bottom()));
    let mut name_truncated = false;
    match edit {
        Some(edit) => {
            let field = Rect::from_min_max(
                pos2(name_rect.left() - 6.0, rect.top() + 3.0),
                pos2(rect.right() - 4.0, rect.bottom() - 3.0),
            );
            rename::field(ui, palette, field, edit, false);
        }
        None => {
            let font = if selected { palette.medium_font(13.0) } else { palette.text_font(13.0) };
            (_, name_truncated) =
                drag.faint(ui, |ui| deco::label_middle_in(ui, name_rect, &entry.display_name(), font, text_color));
        }
    }

    if entry.is_dir() {
        paint(
            painter,
            Rect::from_center_size(pos2(rect.right() - 12.0, rect.center().y), Vec2::splat(10.0)),
            Icon::ChevronRight,
            deco::row_secondary(palette, selected),
        );
    }
    drag.end(ui);
    if entry.is_dir() && crate::dnd::spring_hover(ui, ui.scope_id().with(("quack-col-spring", &entry.path)), drag.here, 0.6) {
        events.push(RowEvent::SpringOpen { column: column_index, row: row_index });
    }
    if name_truncated {
        response.clone().on_hover_text(entry.display_name().into_owned());
    }

    if response.clicked() {
        events.push(RowEvent::Click { column: column_index, row: row_index, double: false });
    }
    if response.double_clicked() {
        events.push(RowEvent::Click { column: column_index, row: row_index, double: true });
    }
    if response.secondary_clicked() {
        events.push(RowEvent::RightClick { column: column_index, row: row_index });
    }
    if response.middle_clicked() {
        events.push(RowEvent::Middle { column: column_index, row: row_index });
    }

    response.context_menu(|ui| {
        let count = menu::target_count(entries, carry, row_index);
        let target = menu::MenuTarget {
            is_dir: entry.is_dir(),
            broken_symlink: entry.kind == qk_core::EntryKind::Symlink && entry.link_target.is_some(),
            path: &entry.path,
            tags: &entry.tags,
            count,
            selected_count: if carry.contains(&row_index) { carry.len() } else { 1 },
        };
        if let Some(action) = menu::row_menu(ui, palette, options, target) {
            events.push(RowEvent::Menu { column: column_index, row: row_index, action });
        }
    });

    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
}

fn dir_label(dir: &Path) -> String {
    match dir.file_name() {
        Some(name) => name.to_string_lossy().into_owned(),
        None => dir.display().to_string(),
    }
}

/// Used by the app to build a stable id per tab.
pub fn tab_id(index: usize) -> Id {
    Id::unique(("quack-tab-content", index))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dragged_column_keeps_its_width_and_the_others_share() {
        assert_eq!(layout_widths(&[None, None, None], 900.0, 200.0), vec![300.0; 3]);
        assert_eq!(layout_widths(&[Some(400.0), None, None], 900.0, 200.0), vec![400.0, 250.0, 250.0]);
        // The last column always shares, whatever it was dragged to.
        assert_eq!(layout_widths(&[None, Some(100.0)], 900.0, 200.0), vec![450.0, 450.0]);
        // Too wide: the dragged ones give way so the last stays on screen.
        let w = layout_widths(&[Some(800.0), None], 900.0, 200.0);
        assert_eq!(w, vec![700.0, 200.0]);
        assert!((w.iter().sum::<f32>() - 900.0).abs() < 0.01);
    }

    #[test]
    fn navigating_from_a_place_opens_the_path() {
        let mut state = ColumnsState::new(PathBuf::from("/"), false);
        state.navigate_from(Some(Path::new("/home/p/Documents")), PathBuf::from("/home/p/Documents/Clients/Orbit"));
        let dirs: Vec<_> = state.stack.iter().map(|c| c.dir.clone()).collect();
        assert_eq!(dirs, ["/home/p/Documents", "/home/p/Documents/Clients", "/home/p/Documents/Clients/Orbit"].map(PathBuf::from));
        assert_eq!(state.stack[0].want.as_deref(), Some(std::ffi::OsStr::new("Clients")));
        assert_eq!(state.stack[2].want, None);

        let entries = Arc::new(vec![
            Entry::new("Acme".into(), "/home/p/Documents/Clients/Acme".into(), qk_core::EntryKind::Dir),
            Entry::new("Orbit".into(), "/home/p/Documents/Clients/Orbit".into(), qk_core::EntryKind::Dir),
        ]);
        state.stack[1].set_entries(entries);
        assert_eq!(state.stack[1].selected, Some(1));
    }

    #[test]
    fn a_refresh_keeps_the_rows_and_finds_the_selection_again() {
        let files = |names: &[&str]| {
            Arc::new(names.iter().map(|n| Entry::new((*n).into(), format!("/a/{n}").into(), qk_core::EntryKind::File)).collect::<Vec<_>>())
        };
        let mut column = Column::new(PathBuf::from("/a"));
        assert!(column.take_request());
        column.set_entries(files(&["x", "y", "z"]));
        assert!(!column.landed());
        column.selected = Some(1);
        let before = column.gen;
        column.refresh();
        assert!(column.gen != before && column.take_request() && !column.take_request());
        assert_eq!(column.entries().map(|e| e.len()), Some(3), "the old rows stay until the new ones arrive");
        // A change while that listing is out does not cancel it: it lists once more after.
        let out = column.gen;
        column.refresh();
        assert_eq!(column.gen, out);
        // A file appeared above the selection: the same file stays selected.
        column.set_entries(files(&["new", "x", "y", "z"]));
        assert_eq!(column.selected, Some(2));
        assert!(column.landed(), "the change seen meanwhile lists again");
        column.refresh();
        assert!(column.take_request());
        // The selected file went away: nothing else takes its place.
        column.set_entries(files(&["new", "x", "z"]));
        assert!(!column.landed());
        assert_eq!(column.selected, None);
    }

    #[test]
    fn a_folder_removed_under_its_open_column_closes_that_column() {
        let dirs = |names: &[&str]| {
            Arc::new(names.iter().map(|n| Entry::new((*n).into(), format!("/a/{n}").into(), qk_core::EntryKind::Dir)).collect::<Vec<_>>())
        };
        let mut state = ColumnsState::new(PathBuf::from("/a"), false);
        state.stack[0].set_entries(dirs(&["b", "c"]));
        state.stack[0].selected = Some(0);
        state.stack.push(Column::new(PathBuf::from("/a/b")));
        state.stack[0].refresh();
        assert!(state.stack[0].take_request());
        state.stack[0].set_entries(dirs(&["b", "c"]));
        state.drop_orphans(0);
        assert_eq!(state.stack.len(), 2, "b is still there");
        state.stack[0].landed();
        state.stack[0].refresh();
        assert!(state.stack[0].take_request());
        state.stack[0].set_entries(dirs(&["c"]));
        state.drop_orphans(0);
        assert_eq!(state.stack.len(), 1);
    }

    #[test]
    fn navigating_outside_the_place_opens_one_column() {
        let mut state = ColumnsState::new(PathBuf::from("/"), false);
        state.navigate_from(Some(Path::new("/media")), PathBuf::from("/tmp/x"));
        assert_eq!(state.stack.len(), 1);
    }

    #[test]
    fn clicking_a_column_advances_navigation_even_when_reopening_the_same_folder() {
        let mut state = ColumnsState::new("/a".into(), false);
        state.stack[0].set_entries(Arc::new(vec![Entry::new(
            "child".into(), "/a/child".into(), qk_core::EntryKind::Dir,
        )]));
        state.stack[0].selected = Some(0);
        state.expand_selection().unwrap();
        let pending_navigation = state.navigation_id();
        let mut actions = Vec::new();
        apply_click(&mut state, 0, 0, false, &mut actions);
        assert_eq!(state.focus_dir(), Path::new("/a/child"));
        assert_ne!(state.navigation_id(), pending_navigation);
        assert!(matches!(&actions[0], ColumnsAction::OpenDir(path) if path == Path::new("/a/child")));
        let after_click = state.navigation_id();
        state.reload_all();
        assert_eq!(state.navigation_id(), after_click, "reload must preserve navigation requests");
    }

    #[test]
    fn a_reload_finds_the_open_folder_again_when_its_parent_changed() {
        let dirs = |names: &[&str]| {
            Arc::new(names.iter().map(|n| Entry::new((*n).into(), format!("/a/{n}").into(), qk_core::EntryKind::Dir)).collect::<Vec<_>>())
        };
        let mut state = ColumnsState::new(PathBuf::from("/a"), false);
        state.stack[0].set_entries(dirs(&["b", "menu", "z"]));
        state.stack[0].selected = Some(1);
        state.stack.push(Column::new(PathBuf::from("/a/menu")));
        state.reload_all();
        assert!(state.stack[0].take_request());
        // A folder appeared above the open one while it was listed again.
        state.stack[0].set_entries(dirs(&["b", "lote", "menu", "z"]));
        assert_eq!(state.stack[0].selected, Some(2));
        state.drop_orphans(0);
        assert_eq!(state.stack.len(), 2, "the open folder stays open");
    }

    #[test]
    fn selecting_in_the_last_column_keeps_pending_navigation() {
        let mut state = ColumnsState::new("/a".into(), false);
        state.stack[0].set_entries(Arc::new(vec![
            Entry::new("x.pdf".into(), "/a/x.pdf".into(), qk_core::EntryKind::File),
            Entry::new("y.pdf".into(), "/a/y.pdf".into(), qk_core::EntryKind::File),
        ]));
        let pending = state.navigation_id();
        state.truncate_after(0);
        assert_eq!(state.navigation_id(), pending);
        assert_eq!(state.stack.len(), 1);
    }
}
