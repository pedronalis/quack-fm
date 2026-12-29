//! Global search results, shown in the content area while a query is active.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use egui::{CornerRadius, CursorIcon, FontId, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};

use qk_core::config::SavedSearch;
use qk_core::{EntryKind, format_relative, format_size};
use qk_index::{IndexHit, KindFilter, SearchFilter};

use crate::deco;
use crate::follow;
use crate::icons::{Icon, paint};
use crate::menu::MenuAction;
use crate::preview::home_relative;
use crate::status_bar;
use crate::theme::Palette;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchAction {
    Select(usize, egui::Modifiers),
    Open(usize),
    Reveal(usize),
    Context(usize, MenuAction),
    /// Relevance or newest first.
    ToggleOrder,
    /// Search only the open folder (true) or every disk.
    Scope(bool),
    /// Search inside the files (true) or their names.
    Content(bool),
    ToggleRegex,
    ToggleCase,
    SaveSearch,
    OpenSaved(usize),
    DeleteSaved(usize),
    Chips(SearchChips),
}

/// The line of a file where the text was found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snippet {
    pub text: String,
    /// The found text, as byte offsets into `text`.
    pub mark: Option<(usize, usize)>,
    /// A PDF's page.
    pub page: Option<u32>,
}

fn dates() -> [(&'static str, u64); 5] {
    [
        (tr!("Any date", "Qualquer data"), 0),
        (tr!("Last 24 hours", "Últimas 24 horas"), 1),
        (tr!("Last 7 days", "Últimos 7 dias"), 7),
        (tr!("Last 30 days", "Últimos 30 dias"), 30),
        (tr!("Last year", "Último ano"), 365),
    ]
}

fn sizes() -> [(&'static str, u64, u64); 4] {
    [
        (tr!("Any size", "Qualquer tamanho"), 0, 0),
        (tr!("Up to 1 MB", "Até 1 MB"), 0, 1_000_000),
        (tr!("1 MB to 100 MB", "1 MB a 100 MB"), 1_000_000, 100_000_000),
        (tr!("Over 100 MB", "Mais de 100 MB"), 100_000_000, u64::MAX),
    ]
}

/// The filters picked on the chips: a kind, and an entry of the date and
/// size lists (0 is any).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchChips {
    pub kind: Option<KindFilter>,
    pub date: usize,
    pub size: usize,
}

impl SearchChips {
    /// The filter, its dates counted back from `now`.
    pub fn filter(&self, now: SystemTime) -> SearchFilter {
        let days = dates().get(self.date).map_or(0, |(_, days)| *days);
        let since = (days > 0).then(|| now.checked_sub(Duration::from_secs(days * 86_400))).flatten();
        let size = sizes().get(self.size).filter(|_| self.size > 0).map(|(_, low, high)| (*low, *high));
        SearchFilter { kind: self.kind, since, size, tag_bit: None }
    }
}

pub struct SearchView<'a> {
    pub query: &'a str,
    /// Listing a tag's files instead of a name search: its name.
    pub tag: Option<&'a str>,
    /// The tag listing stopped at its limit; there are more.
    pub capped: bool,
    pub hits: &'a [IndexHit],
    pub selected: Option<usize>,
    pub selected_set: &'a BTreeSet<usize>,
    /// Files in the index and disks it covers, for the header and the empty state.
    pub indexed: Option<usize>,
    pub disks: usize,
    pub elapsed_ms: Option<u64>,
    /// Newest first instead of the index's relevance.
    pub by_date: bool,
    /// A name search can stay inside the open folder: its name, and whether
    /// it does.
    pub folder: Option<(&'a str, bool)>,
    /// Searching inside the files; the line found in each.
    pub content: bool,
    pub regex: bool,
    pub case_sensitive: bool,
    pub missing_rg: bool,
    pub saved_searches: &'a [SavedSearch],
    pub snippets: &'a HashMap<PathBuf, Snippet>,
    /// A search inside the files is still going.
    pub running: bool,
    pub chips: SearchChips,
}

const PAD_X: f32 = 22.0;

impl SearchView<'_> {
    /// "1,284,902 files on 4 disks".
    fn scope(&self) -> Option<String> {
        let files = self.indexed?;
        let disks = if self.disks == 1 { tr!("1 disk", "1 disco").to_string() } else { trf!("{} disks", "{} discos", self.disks) };
        Some(trf!("{} on {disks}", "{} em {disks}", status_bar::files(files)))
    }
}

pub fn show(ui: &mut Ui, palette: &Palette, view: &SearchView) -> Option<SearchAction> {
    let rect = ui.max_rect();
    let inner = Rect::from_min_max(pos2(rect.left() + PAD_X, rect.top() + 18.0), pos2(rect.right() - PAD_X, rect.bottom()));
    let head = Rect::from_min_size(inner.min, vec2(inner.width(), 30.0));
    let (scope_left, scoped) = match view.folder {
        Some((folder, here)) => scope_switch(ui, palette, head, folder, here),
        None => (head.right(), None),
    };
    // Name searches (and tag+text combos) get the mode, filters and saved searches.
    let (top, filtered) = match view.tag {
        Some(_) if view.query.trim().is_empty() && view.saved_searches.is_empty() => (head.bottom(), None),
        _ => {
            let bar = Rect::from_min_size(pos2(inner.left(), head.bottom() + 12.0), vec2(inner.width(), 30.0));
            (bar.bottom(), filter_bar(ui, palette, bar, view))
        }
    };
    let action = show_results(ui, palette, view, rect, inner, head.with_max_x(scope_left - 12.0), top);
    scoped.map(SearchAction::Scope).or(filtered).or(action)
}

/// "Name | Content", a rule, then the Type, Date and Size chips.
fn filter_bar(ui: &Ui, palette: &Palette, bar: Rect, view: &SearchView) -> Option<SearchAction> {
    let mut action = deco::segmented(ui, palette, bar.min, "quack-search-mode", &[tr!("Name", "Nome"), tr!("Content", "Conteúdo")], usize::from(view.content))
        .map(|index| SearchAction::Content(index == 1));
    let seg_w = deco::segmented_width(ui, palette, &[tr!("Name", "Nome"), tr!("Content", "Conteúdo")]);
    let rule_x = bar.left() + seg_w + 8.5;
    ui.painter().line_segment(
        [pos2(rule_x, bar.center().y - 9.0), pos2(rule_x, bar.center().y + 9.0)],
        Stroke::new(palette.hairline(), palette.separator_strong),
    );
    let mut x = rule_x + 9.0;
    let chips = view.chips;
    // rg finds files only: no folder kind while searching inside them.
    let offered: Vec<KindFilter> = KindFilter::ALL.into_iter().filter(|k| !(view.content && *k == KindFilter::Folders)).collect();
    let kinds: Vec<&str> = std::iter::once(tr!("Any type", "Qualquer tipo")).chain(offered.iter().map(|k| k.label())).collect();
    let kind_at = chips.kind.and_then(|k| offered.iter().position(|a| *a == k)).map_or(0, |i| i + 1);
    let dates: Vec<&str> = dates().iter().map(|(label, _)| *label).collect();
    let sizes: Vec<&str> = sizes().iter().map(|(label, ..)| *label).collect();
    let lists: [(&str, &[&str], usize); 3] = [(tr!("Type", "Tipo"), &kinds, kind_at), (tr!("Date", "Data"), &dates, chips.date), (tr!("Size", "Tamanho"), &sizes, chips.size)];
    for (index, (name, items, at)) in lists.into_iter().enumerate() {
        let (width, picked) = chip(ui, palette, pos2(x, bar.center().y), name, items, at);
        x += width + 8.0;
        let Some(picked) = picked else { continue };
        let mut next = chips;
        match index {
            0 => next.kind = picked.checked_sub(1).map(|i| offered[i]),
            1 => next.date = picked,
            _ => next.size = picked,
        }
        action = Some(SearchAction::Chips(next));
    }
    if view.content {
        if let Some((w, clicked)) = toggle_pill(ui, palette, pos2(x, bar.center().y), "Aa", view.case_sensitive, "quack-search-case", tr!("Match case", "Diferenciar maiúsculas")) {
            x += w + 6.0;
            if clicked {
                action = Some(SearchAction::ToggleCase);
            }
        }
        if let Some((w, clicked)) = toggle_pill(ui, palette, pos2(x, bar.center().y), ".*", view.regex, "quack-search-regex", tr!("Regular expression", "Expressão regular")) {
            x += w + 8.0;
            if clicked {
                action = Some(SearchAction::ToggleRegex);
            }
        }
    }
    if !view.query.trim().is_empty() {
        let already = view.saved_searches.iter().any(|s| s.query == view.query.trim() && s.content == view.content);
        if !already {
            if let Some((w, clicked)) = toggle_pill(ui, palette, pos2(x, bar.center().y), tr!("Save", "Salvar"), false, "quack-search-save", tr!("Save current search", "Salvar busca atual")) {
                x += w + 8.0;
                if clicked {
                    action = Some(SearchAction::SaveSearch);
                }
            }
        }
    }
    for (idx, saved) in view.saved_searches.iter().enumerate() {
        if x + 60.0 > bar.right() {
            break;
        }
        let font = palette.text_font(12.0);
        let label = &saved.name;
        let text_w = deco::line(ui, label, font.clone(), palette.text_secondary, 140.0).size().x;
        let pill_w = (10.0 + text_w + 18.0).min(bar.right() - x);
        if pill_w < 36.0 {
            break;
        }
        let rect = Rect::from_min_size(pos2(x, bar.center().y - 13.0), vec2(pill_w, 26.0));
        let close_rect = Rect::from_center_size(pos2(rect.right() - 10.0, rect.center().y), Vec2::splat(16.0));
        let resp = ui.interact(rect, egui::Id::unique(("quack-saved-search", idx)), Sense::click());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
        let close_resp = ui.interact(close_rect, egui::Id::unique(("quack-saved-search-del", idx)), Sense::click());
        close_resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, trf!("Remove search {label}", "Remover busca {label}")));
        let radius = CornerRadius::same(6);
        if resp.hovered() || close_resp.hovered() {
            ui.painter().rect_filled(rect, radius, palette.hover);
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        ui.painter().rect_stroke(rect, radius, Stroke::new(palette.hairline(), palette.separator), StrokeKind::Inside);
        deco::label_in(ui, Rect::from_min_max(pos2(rect.left() + 8.0, rect.top()), pos2(close_rect.left() - 2.0, rect.bottom())), label, font, palette.text_secondary);
        paint(ui.painter(), Rect::from_center_size(close_rect.center(), Vec2::splat(10.0)), Icon::Close, if close_resp.hovered() { palette.text } else { palette.text_tertiary });
        if close_resp.clicked() {
            action = Some(SearchAction::DeleteSaved(idx));
        } else if resp.clicked() {
            action = Some(SearchAction::OpenSaved(idx));
        }
        x += pill_w + 6.0;
    }
    action
}

fn toggle_pill(
    ui: &Ui,
    palette: &Palette,
    left_center: egui::Pos2,
    label: &str,
    on: bool,
    id: &str,
    tip: &str,
) -> Option<(f32, bool)> {
    let font = palette.medium_font(12.0);
    let text_w = deco::line(ui, label, font.clone(), palette.text, 120.0).size().x;
    let rect = Rect::from_min_size(pos2(left_center.x, left_center.y - 14.0), vec2(text_w + 16.0, 28.0));
    let response = ui.interact(rect, egui::Id::unique(id), Sense::click()).on_hover_text(tip);
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, label));
    let radius = CornerRadius::same(6);
    if on {
        ui.painter().rect_filled(rect, radius, palette.raised);
        ui.painter().rect_stroke(rect, radius, Stroke::new(palette.hairline(), palette.text_tertiary), StrokeKind::Inside);
    } else {
        if response.hovered() {
            ui.painter().rect_filled(rect, radius, palette.hover);
        }
        ui.painter().rect_stroke(rect, radius, Stroke::new(palette.hairline(), palette.separator_strong), StrokeKind::Inside);
    }
    deco::label_center(ui, rect, label, font, if on || response.hovered() { palette.text } else { palette.text_secondary });
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    Some((rect.width(), response.clicked()))
}

/// A filter chip: its name while nothing is picked, else the choice. Returns
/// its width and the entry picked in its menu.
fn chip(ui: &Ui, palette: &Palette, left_center: egui::Pos2, name: &str, items: &[&str], at: usize) -> (f32, Option<usize>) {
    let on = at > 0;
    let label = if on { items[at] } else { name };
    let font = palette.text_font(12.5);
    let text_w = deco::line(ui, label, font.clone(), palette.text, 300.0).size().x;
    let rect = Rect::from_min_size(pos2(left_center.x, left_center.y - 14.0), vec2(10.0 + text_w + 6.0 + 12.0 + 10.0, 28.0));
    let response = ui.interact(rect, egui::Id::unique(("quack-search-chip", name)), Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    let painter = ui.painter();
    let radius = CornerRadius::same(6);
    if on {
        painter.rect_filled(rect, radius, palette.raised);
    } else {
        if response.hovered() {
            painter.rect_filled(rect, radius, palette.hover);
        }
        painter.rect_stroke(rect, radius, Stroke::new(palette.hairline(), palette.separator_strong), StrokeKind::Inside);
    }
    let color = if on || response.hovered() { palette.text } else { palette.text_secondary };
    deco::label_in(ui, Rect::from_min_size(pos2(rect.left() + 10.0, rect.top()), vec2(text_w + 1.0, rect.height())), label, font, color);
    let chevron = Rect::from_center_size(pos2(rect.right() - 16.0, rect.center().y), Vec2::splat(12.0));
    paint(painter, chevron, Icon::ChevronDown, if on { palette.text_secondary } else { palette.text_tertiary });
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let mut picked = None;
    egui::Popup::menu(&response).width(palette.m.menu_w).show(|ui| {
        crate::menu::begin(ui, palette);
        for (index, item) in items.iter().enumerate() {
            let icon = (index == at).then_some(Icon::Check);
            if crate::menu::row(ui, palette, icon, item, true).0.clicked() {
                picked = Some(index).filter(|i| *i != at);
                ui.close();
            }
        }
    });
    (rect.width(), picked)
}

/// "All disks | <folder>" at the end of the head line. Returns where it
/// starts and the side clicked.
fn scope_switch(ui: &Ui, palette: &Palette, head: Rect, folder: &str, here: bool) -> (f32, Option<bool>) {
    let font = palette.medium_font(12.5);
    let labels = [(tr!("All disks", "Todos os discos"), false), (folder, true)];
    let widths: Vec<f32> = labels
        .iter()
        .map(|(label, _)| {
            deco::line(ui, label, font.clone(), palette.text, palette.m.scope_label_max).size().x
                + palette.m.scope_pad * 2.0
        })
        .collect();
    let total = widths.iter().sum::<f32>() + 6.0;
    let frame = Rect::from_min_max(pos2(head.right() - total, head.top()), head.max);
    let painter = ui.painter();
    painter.rect_filled(frame, CornerRadius::same(palette.m.item_radius + 2), palette.sidebar);
    painter.rect_stroke(
        frame,
        CornerRadius::same(palette.m.item_radius + 2),
        Stroke::new(palette.m.rule, palette.separator),
        egui::StrokeKind::Inside,
    );
    let mut x = frame.left() + 3.0;
    let mut clicked = None;
    for ((label, side), width) in labels.into_iter().zip(widths) {
        let seg = Rect::from_min_size(pos2(x, frame.top() + 3.0), vec2(width, frame.height() - 6.0));
        let on = side == here;
        let response = ui.interact(seg, egui::Id::unique(("quack-search-scope", side)), Sense::click());
        response.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, on, label));
        if on {
            painter.rect_filled(seg, CornerRadius::same(palette.m.item_radius), palette.raised);
        }
        let color = if on || response.hovered() { palette.text } else { palette.text_tertiary };
        deco::label_center(ui, seg, label, font.clone(), color);
        if response.hovered() && !on {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        if response.clicked() && !on {
            clicked = Some(side);
        }
        x += width;
    }
    (frame.left(), clicked)
}

fn show_results(
    ui: &mut Ui,
    palette: &Palette,
    view: &SearchView,
    rect: Rect,
    inner: Rect,
    head: Rect,
    top: f32,
) -> Option<SearchAction> {

    if view.hits.is_empty() {
        let center = rect.center();
        paint(
            ui.painter(),
            Rect::from_center_size(pos2(center.x, center.y - 46.0), Vec2::splat(28.0)),
            Icon::Search,
            palette.text_tertiary,
        );
        let title = Rect::from_center_size(pos2(center.x, center.y), vec2(rect.width() - 48.0, 24.0));
        let text = match view.tag {
            Some(tag) if view.query.trim().is_empty() => trf!("Nothing tagged {tag}", "Nada com a tag {tag}"),
            _ if view.missing_rg && view.content => tr!("ripgrep (rg) not found", "ripgrep (rg) não encontrado").to_string(),
            _ if view.running => trf!("Searching for “{}”…", "Procurando “{}”…", view.query),
            _ => trf!("No results for “{}”", "Nada para “{}”", view.query),
        };
        deco::label_center(ui, title, &text, palette.medium_font(17.0), palette.text);
        if view.missing_rg && view.content {
            let line = Rect::from_center_size(pos2(center.x, center.y + 31.0), vec2(rect.width() - 48.0, 20.0));
            deco::label_center(
                ui,
                line,
                tr!("Install the ripgrep package to search inside files.", "Instale o pacote ripgrep para buscar dentro dos arquivos."),
                palette.text_font(13.0),
                palette.text_tertiary,
            );
            return None;
        }
        if view.running || view.content {
            return None;
        }
        if let Some((folder, true)) = view.folder {
            let line = Rect::from_center_size(pos2(center.x, center.y + 31.0), vec2(rect.width() - 48.0, 20.0));
            let detail = trf!("Searched only in “{folder}”.", "Procurado só em “{folder}”.");
            deco::label_center(ui, line, &detail, palette.text_font(13.0), palette.text_tertiary);
        } else if let Some(files) = view.indexed {
            let disks = if view.disks == 1 { tr!("1 disk", "1 disco").to_string() } else { trf!("{} disks", "{} discos", view.disks) };
            let detail = trf!("Searched {} on {disks}.", "Procurado em {} de {disks}.", status_bar::files(files));
            let line = Rect::from_center_size(pos2(center.x, center.y + 31.0), vec2(rect.width() - 48.0, 20.0));
            deco::label_center(ui, line, &detail, palette.text_font(13.0), palette.text_tertiary);
        }
        return None;
    }

    // Count, query and how wide the search was.
    let count = match view.hits.len() {
        1 => tr!("1 result", "1 resultado").to_string(),
        n => trf!("{n} results", "{n} resultados"),
    };
    let title = match view.tag {
        Some(tag) => {
            let more = if view.capped { tr!("More than ", "Mais de ") } else { "" };
            trf!("{more}{} tagged {tag}", "{more}{} com a tag {tag}", status_bar::count(view.hits.len(), "item", tr!("items", "itens")))
        }
        None => trf!("{}{count} for “{}”", "{}{count} para “{}”", if view.capped { tr!("More than ", "Mais de ") } else { "" }, view.query),
    };
    let drawn = deco::label_in(ui, head, &title, palette.medium_font(13.5), palette.text);
    let here = view.folder.is_some_and(|(_, here)| here);
    let mut meta: Vec<String> = view.scope().filter(|_| !here).into_iter().collect();
    meta.extend(view.elapsed_ms.map(|ms| format!("{ms} ms")));
    let meta_rect = Rect::from_min_max(pos2(drawn.right() + 14.0, head.top()), head.max);
    deco::label_in(ui, meta_rect, &meta.join(" · "), palette.text_font(12.5), palette.text_tertiary);

    let header = Rect::from_min_size(pos2(inner.left(), top + 14.0), vec2(inner.width(), palette.m.list_header_h));
    let head_cells = cells(header.shrink2(vec2(12.0, 0.0)));
    deco::label_in(ui, head_cells.name, tr!("Name", "Nome"), palette.label_font(), palette.text_tertiary);
    if head_cells.place.width() > 24.0 {
        deco::label_in(ui, head_cells.place, tr!("Where", "Onde"), palette.label_font(), palette.text_tertiary);
    }
    deco::label_right(ui, head_cells.size, tr!("Size", "Tamanho"), palette.label_font(), palette.text_tertiary);
    let mut toggled = false;
    // The order switch: names the current order, a chevron says it changes.
    let order = match (view.by_date, view.tag) {
        (true, _) => tr!("Modified", "Modificado"),
        (false, Some(_)) => tr!("Name", "Nome"),
        (false, None) if view.content => tr!("Name", "Nome"),
        (false, None) => tr!("Relevance", "Relevância"),
    };
    let response = ui.interact(head_cells.modified, ui.scope_id().with("quack-search-order"), Sense::click());
    let color = if response.hovered() { palette.text } else { palette.text_secondary };
    let drawn = deco::label_in(ui, head_cells.modified, order, palette.label_font(), color);
    paint(
        ui.painter(),
        Rect::from_center_size(pos2(drawn.right() + 9.0, head_cells.modified.center().y), Vec2::splat(11.0)),
        Icon::ChevronDown,
        color,
    );
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    if response.clicked() {
        toggled = true;
    }
    deco::rule(
        ui.painter(),
        pos2(header.left(), header.bottom() - 0.5),
        pos2(header.right(), header.bottom() - 0.5),
        palette.separator,
        palette,
    );

    let mut action = toggled.then_some(SearchAction::ToggleOrder);
    let body = Rect::from_min_max(pos2(rect.left(), header.bottom()), rect.max);
    let mut body_ui = ui.new_child(egui::UiBuilder::new().max_rect(body));
    // Rows touch: show_rows counts their height with this spacing.
    body_ui.spacing_mut().item_spacing = Vec2::ZERO;
    // A search inside the files shows the line found under each name.
    let row_h = if view.content { palette.m.row_h + 22.0 } else { palette.m.row_h };
    let scroll_id = egui::Id::unique("quack-search-scroll-follow");
    let follow_at = follow::offset(
        ui,
        scroll_id,
        view.selected.map(|index| index as f32 * row_h),
        follow::Rows { row_h, view_h: body.height() },
    );
    let mut scroll = egui::ScrollArea::vertical().id_salt("quack-search-results").auto_shrink([false, false]);
    if let Some(y) = follow_at {
        scroll = scroll.vertical_scroll_offset(y);
    }
    let output = scroll.show_rows(
        &mut body_ui,
        row_h,
        view.hits.len(),
        |ui, range| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            for index in range {
                let hit = &view.hits[index];
                let (line, response) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
                let row = Rect::from_min_max(pos2(inner.left(), line.top()), pos2(inner.right(), line.bottom()));
                let selected = view.selected == Some(index) || view.selected_set.contains(&index);
                let painter = ui.painter();
                if selected {
                    painter.rect_filled(row, CornerRadius::same(palette.m.item_radius), palette.selection);
                    if view.selected == Some(index) {
                        crate::deco::focus_ring(painter, row, CornerRadius::same(palette.m.item_radius), palette);
                    }
                } else {
                    if response.hovered() {
                        painter.rect_filled(row, CornerRadius::same(palette.m.item_radius), palette.hover);
                    }
                    deco::rule(painter, pos2(row.left(), row.bottom() - 0.5), pos2(row.right(), row.bottom() - 0.5), palette.separator, palette);
                }

                let c = cells(row.shrink2(vec2(12.0, 0.0)));
                let art = pos2(c.name.left() + 14.0, row.center().y);
                crate::art::paint(painter, Rect::from_center_size(art, Vec2::splat(20.0)), crate::art::for_name(&hit.name, hit.kind));
                let name_rect = Rect::from_min_max(pos2(c.name.left() + 42.0, row.top()), pos2(c.name.right() - 12.0, row.bottom()));
                let name_truncated = match view.snippets.get(&hit.path).filter(|_| view.content) {
                    Some(snippet) => {
                        let mid = row.center().y;
                        let top = Rect::from_min_max(pos2(name_rect.left(), mid - 19.0), pos2(name_rect.right(), mid + 1.0));
                        let bottom = Rect::from_min_max(pos2(name_rect.left(), mid + 1.0), pos2(name_rect.right(), mid + 19.0));
                        let (_, truncated) = deco::label_middle_in(ui, top, &hit.name, palette.text_font(13.0), palette.text);
                        let prefix = snippet.page.map(|page| trf!("Page {page} · ", "Página {page} · ")).unwrap_or_default();
                        let text = format!("{prefix}{}", snippet.text);
                        let mark = snippet.mark.map(|(a, b)| (a + prefix.len(), b + prefix.len()));
                        marked(ui, bottom, &text, palette.text_font(12.0), palette.text_tertiary, mark, palette);
                        truncated
                    }
                    None => highlighted_name(ui, palette, name_rect, &hit.name, view.query),
                };

                let place = hit.path.parent().map(home_relative).unwrap_or_default();
                let place_truncated = if c.place.width() > 24.0 {
                    let (_, truncated) = deco::label_middle_in(ui, c.place, &place, palette.text_font(13.0), palette.text_secondary);
                    truncated
                } else {
                    false
                };
                match (name_truncated, place_truncated) {
                    (true, true) => {
                        response.clone().on_hover_text(format!("{}\n{}", hit.name, place));
                    }
                    (true, false) => {
                        response.clone().on_hover_text(&hit.name);
                    }
                    (false, true) => {
                        response.clone().on_hover_text(&place);
                    }
                    (false, false) => {}
                }
                let size = if hit.kind == EntryKind::Dir { String::new() } else { format_size(hit.size) };
                deco::label_right(ui, c.size, &size, palette.text_font(13.0), palette.text_secondary);
                let date = hit.mtime.map(format_relative).unwrap_or_default();
                deco::label_in(ui, c.modified, &date, palette.text_font(13.0), palette.text_secondary);

                if response.hovered() {
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                }
                if response.clicked() {
                    let mods = ui.input(|i| i.modifiers);
                    action = Some(SearchAction::Select(index, mods));
                }
                response.context_menu(|ui| {
                    let mut picked = None;
                    let multi = view.selected_set.len() > 1 && view.selected_set.contains(&index);
                    crate::menu::begin(ui, palette);
                    crate::menu::item(ui, palette, Some(Icon::Open), tr!("Open", "Abrir"), "Enter", true, MenuAction::Open, &mut picked);
                    crate::menu::item(ui, palette, Some(Icon::Folder), tr!("Show in folder", "Mostrar na pasta"), "", true, MenuAction::RevealInFolder, &mut picked);
                    crate::menu::divider(ui, palette);
                    crate::menu::item(ui, palette, Some(Icon::Copy), tr!("Copy", "Copiar"), "Ctrl C", true, MenuAction::Copy, &mut picked);
                    crate::menu::item(
                        ui,
                        palette,
                        Some(Icon::Copy),
                        if multi { tr!("Copy paths", "Copiar caminhos") } else { tr!("Copy path", "Copiar caminho") },
                        "",
                        true,
                        MenuAction::CopyPath,
                        &mut picked,
                    );
                    crate::menu::divider(ui, palette);
                    crate::menu::item(ui, palette, Some(Icon::Trash), tr!("Move to Trash", "Mover para a Lixeira"), "Del", true, MenuAction::MoveToTrash, &mut picked);
                    if let Some(menu_act) = picked {
                        action = Some(match menu_act {
                            MenuAction::RevealInFolder => SearchAction::Reveal(index),
                            MenuAction::Open => SearchAction::Open(index),
                            other => SearchAction::Context(index, other),
                        });
                    }
                });
                if response.double_clicked() {
                    action = Some(SearchAction::Open(index));
                }
            }
        },
    );
    follow::store(ui, scroll_id, output.state.clamped_offset().y);
    action
}

struct Cells {
    name: Rect,
    place: Rect,
    size: Rect,
    modified: Rect,
}

fn cells(row: Rect) -> Cells {
    let modified = Rect::from_min_max(pos2(row.right() - 110.0, row.top()), row.max);
    let size = Rect::from_min_max(pos2(modified.left() - 24.0 - 90.0, row.top()), pos2(modified.left() - 24.0, row.bottom()));
    let rest = size.left() - 24.0 - row.left();
    // Narrow windows drop "Where" (the preview shows the folder): the name needs the room.
    let share = if rest < 360.0 { 1.0 } else { 0.48 };
    let name = Rect::from_min_max(row.min, pos2(row.left() + rest * share, row.bottom()));
    let place = Rect::from_min_max(pos2(name.right(), row.top()), pos2(size.left() - 24.0, row.bottom()));
    Cells { name, place, size, modified }
}

/// The name with the matched part on a soft plate, the way the eye finds it.
fn highlighted_name(ui: &Ui, palette: &Palette, rect: Rect, name: &str, query: &str) -> bool {
    let lower = name.to_lowercase();
    let needle = query.trim().to_lowercase();
    // Byte offsets only line up when lowercasing kept the lengths.
    let mark = (!needle.is_empty() && lower.len() == name.len())
        .then(|| lower.find(&needle))
        .flatten()
        .map(|start| (start, start + needle.len()));
    let (drawn, truncated) = deco::label_middle_in(ui, rect, name, palette.text_font(13.0), palette.text);
    if !truncated {
        if let Some((start, end)) = mark {
            paint_mark(ui, drawn, name, palette.text_font(13.0), palette.text, (start, end), palette);
        }
    }
    truncated
}

fn paint_mark(ui: &Ui, drawn: Rect, text: &str, font: FontId, color: egui::Color32, (start, end): (usize, usize), palette: &Palette) {
    if end > text.len() || !text.is_char_boundary(start) || !text.is_char_boundary(end) {
        return;
    }
    let before = deco::line(ui, &text[..start], font.clone(), color, 1000.0).size().x;
    let width = deco::line(ui, &text[start..end], font.clone(), color, 1000.0).size().x;
    if drawn.left() + before + width > drawn.right() + 0.5 {
        return;
    }
    let plate = Rect::from_min_size(pos2(drawn.left() + before - 1.0, drawn.top() - 1.0), vec2(width + 2.0, drawn.height() + 2.0));
    let painter = ui.painter();
    painter.rect_filled(plate, CornerRadius::same(3), palette.text.gamma_multiply(0.16));
    painter.galley(pos2(drawn.left() + before, drawn.top()), deco::line(ui, &text[start..end], font, palette.text, 1000.0), palette.text);
}

/// `text` with the bytes `mark` on a soft plate, in full color; no plate when
/// the mark falls in the cut-off end.
fn marked(ui: &Ui, rect: Rect, text: &str, font: FontId, color: egui::Color32, mark: Option<(usize, usize)>, palette: &Palette) {
    let drawn = deco::label_in(ui, rect, text, font.clone(), color);
    if let Some(span) = mark {
        paint_mark(ui, drawn, text, font, color, span, palette);
    }
}
