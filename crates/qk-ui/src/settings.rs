//! The Settings tab: a sidebar of sections and one section at a time,
//! each a column of rows with the label on the left and its control on the
//! right. Controls change the `Config` they are given in place; the app
//! compares it with the one it had and applies the difference.

use std::path::{Path, PathBuf};

use egui::{Color32, CornerRadius, CursorIcon, Id, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};

use qk_core::{
    Config, DateStyle, Density, FirstColumn, FolderSize, Language, ListColumn, SortKey, ThemeChoice, ViewKind,
};

use crate::deco;
use crate::icons::{Icon, paint};
use crate::status_bar::{self, IndexState};
use crate::theme::Palette;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Section {
    #[default]
    Appearance,
    Accessibility,
    Columns,
    List,
    Files,
    Index,
    Keyboard,
    Tags,
    Actions,
    About,
}

impl Section {
    pub const ALL: [Section; 10] = [
        Self::Appearance,
        Self::Accessibility,
        Self::Columns,
        Self::List,
        Self::Files,
        Self::Index,
        Self::Keyboard,
        Self::Tags,
        Self::Actions,
        Self::About,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Appearance => tr!("Appearance", "Aparência"),
            Self::Accessibility => tr!("Accessibility", "Acessibilidade"),
            Self::Columns => tr!("Columns", "Colunas"),
            Self::List => tr!("List", "Lista"),
            Self::Files => tr!("Files", "Arquivos"),
            Self::Index => tr!("Search and index", "Busca e índice"),
            Self::Keyboard => tr!("Keyboard", "Teclado"),
            Self::Tags => "Tags",
            Self::Actions => tr!("Actions", "Ações"),
            Self::About => tr!("About", "Sobre"),
        }
    }

    fn icon(self) -> Icon {
        match self {
            Self::Appearance => Icon::Appearance,
            Self::Accessibility => Icon::Accessibility,
            Self::Columns => Icon::Columns,
            Self::List => Icon::List,
            Self::Files => Icon::Folder,
            Self::Index => Icon::Search,
            Self::Keyboard => Icon::Keyboard,
            Self::Tags => Icon::Tag,
            Self::Actions => Icon::Terminal,
            Self::About => Icon::Info,
        }
    }
}

/// A folder the index covers and how many items it holds there, once known.
#[derive(Clone, Debug, PartialEq)]
pub struct IndexRoot {
    pub path: PathBuf,
    pub count: Option<i64>,
}

pub struct SettingsView<'a> {
    pub section: Section,
    pub index: IndexState,
    pub roots: &'a [IndexRoot],
    /// Mounted local disks not yet covered by `index_roots`, for one-click add.
    pub suggested_roots: &'a [PathBuf],
    /// Files per tag bit, once the index has counted them.
    pub tag_counts: &'a std::collections::HashMap<u8, i64>,
    /// Files with any tag, each counted once.
    pub tagged_files: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SettingsAction {
    Section(Section),
    ResetDefaults,
    AddIndexRoot,
    AddIndexRootPath(PathBuf),
    RemoveIndexRoot(PathBuf),
    AddIndexExclude,
    RemoveIndexExclude(String),
    Rebuild,
    /// Open the new-tag editor.
    NewTag,
    /// Ask before deleting this tag (by id) and taking it off its files.
    DeleteTag(String),
    /// Open the project's page in the browser.
    ProjectPage,
}

/// The sections, with Restore defaults pinned at the bottom.
pub fn sidebar(ui: &mut Ui, palette: &Palette, section: Section) -> Option<SettingsAction> {
    let full = ui.max_rect();
    let mut action = None;
    let row_h = palette.m.sidebar_row_h;
    let mut y = full.top() + 14.0;
    for item in Section::ALL {
        let rect = Rect::from_min_size(pos2(full.left() + 10.0, y), vec2(full.width() - 20.0, row_h));
        if side_row(ui, palette, rect, item.icon(), item.label(), item == section) {
            action = Some(SettingsAction::Section(item));
        }
        y += row_h + 1.0;
    }

    let foot = full.bottom() - 48.0;
    deco::rule(
        ui.painter(),
        pos2(full.left() + 10.0, foot + 0.5),
        pos2(full.right() - 10.0, foot + 0.5),
        palette.separator,
        palette,
    );
    let rect = Rect::from_min_size(pos2(full.left() + 10.0, foot + 10.0), vec2(full.width() - 20.0, row_h));
    if side_row(ui, palette, rect, Icon::Reset, tr!("Restore defaults", "Restaurar padrões"), false) {
        action = Some(SettingsAction::ResetDefaults);
    }
    action
}

fn side_row(ui: &Ui, palette: &Palette, rect: Rect, icon: Icon, label: &str, selected: bool) -> bool {
    let response = ui.interact(rect, Id::unique(("quack-settings-side", label)), Sense::click());
    if selected {
        ui.painter().rect_filled(rect, CornerRadius::same(7), palette.selection);
    } else if response.hovered() {
        ui.painter().rect_filled(rect, CornerRadius::same(7), palette.hover);
    }
    paint(
        ui.painter(),
        Rect::from_center_size(pos2(rect.left() + 16.0, rect.center().y), Vec2::splat(15.0)),
        icon,
        if selected { palette.text } else { palette.text_tertiary },
    );
    let text =
        Rect::from_min_max(pos2(rect.left() + 34.0, rect.top()), pos2(rect.right() - 8.0, rect.bottom()));
    let font = if selected { palette.medium_font(13.0) } else { palette.text_font(13.0) };
    deco::label_in(ui, text, label, font, deco::row_text(palette, selected));
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    response.clicked()
}

/// One section. Changes land in `config` right away.
pub fn show(
    ui: &mut Ui,
    palette: &Palette,
    view: &SettingsView,
    config: &mut Config,
) -> Option<SettingsAction> {
    let full = ui.max_rect();
    let mut action = None;
    let pad = palette.m.settings_pad;
    let width = (full.width() - pad[1] * 2.0).min(palette.m.settings_w).max(200.0);
    let mut body = ui.new_child(egui::UiBuilder::new().max_rect(full));
    egui::ScrollArea::vertical()
        .id_salt(("quack-settings", view.section as u8))
        .auto_shrink([false, false])
        .show(&mut body, |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            ui.add_space(pad[0]);
            ui.horizontal_top(|ui| {
                ui.add_space(pad[1]);
                ui.vertical(|ui| {
                    ui.set_width(width);
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    let mut page = Page { ui, palette, width, action: &mut action };
                    if view.section == Section::Tags {
                        let tags = status_bar::count(config.tags.len(), "tag", "tags");
                        let count = match view.tagged_files {
                            Some(files) => format!(
                                "{tags} · {}",
                                status_bar::files(files.max(0) as usize)
                            ),
                            None => tags,
                        };
                        page.title_with(view.section.label(), Some(&count));
                    } else if view.section != Section::Actions {
                        page.title(view.section.label());
                    }
                    match view.section {
                        Section::Appearance => appearance(&mut page, config),
                        Section::Accessibility => accessibility(&mut page, config),
                        Section::Columns => columns(&mut page, config),
                        Section::List => list(&mut page, config),
                        Section::Files => files(&mut page, config),
                        Section::Index => index(&mut page, config, view),
                        Section::Keyboard => keyboard(&mut page, config),
                        Section::Tags => crate::tag_list::show(&mut page, config, view),
                        Section::Actions => crate::action_list::show(&mut page, config),
                        Section::About => about(&mut page, config),
                    }
                    page.ui.add_space(pad[0]);
                });
            });
        });
    action
}

/// The section being laid out: rows stack down its column.
pub(crate) struct Page<'u, 'a> {
    pub(crate) ui: &'u mut Ui,
    pub(crate) palette: &'u Palette,
    pub(crate) width: f32,
    action: &'a mut Option<SettingsAction>,
}

impl Page<'_, '_> {
    fn title(&mut self, text: &str) {
        self.title_with(text, None);
    }

    /// The title, and a count beside it in small grey type.
    fn title_with(&mut self, text: &str, count: Option<&str>) {
        let (rect, _) = self.ui.allocate_exact_size(vec2(self.width, 22.0), Sense::hover());
        let drawn = deco::label_in(self.ui, rect, text, self.palette.medium_font(17.0), self.palette.text);
        if let Some(count) = count {
            let rest = Rect::from_min_max(pos2(drawn.right() + 12.0, rect.top() + 1.0), rect.max);
            deco::label_in(self.ui, rest, count, self.palette.text_font(12.0), self.palette.text_tertiary);
        }
        self.ui.add_space(18.0);
    }

    pub(crate) fn gap(&mut self, height: f32) {
        self.ui.add_space(height);
    }

    /// A row: the label on the left, a fine rule under it (and over it when it
    /// opens a group). Returns where the control goes.
    fn row(&mut self, label: &str, first: bool) -> Rect {
        let palette = self.palette;
        let (rect, _) =
            self.ui.allocate_exact_size(vec2(self.width, palette.m.settings_row_h), Sense::hover());
        if first {
            deco::rule(
                self.ui.painter(),
                pos2(rect.left(), rect.top() + 0.5),
                pos2(rect.right(), rect.top() + 0.5),
                palette.separator,
                palette,
            );
        }
        deco::rule(
            self.ui.painter(),
            pos2(rect.left(), rect.bottom() - 0.5),
            pos2(rect.right(), rect.bottom() - 0.5),
            palette.separator,
            palette,
        );
        deco::label_in(self.ui, rect, label, palette.text_font(13.0), palette.text);
        rect
    }

    fn segmented(
        &mut self,
        label: &str,
        first: bool,
        options: &[(&str, Option<Icon>)],
        active: usize,
    ) -> Option<usize> {
        let rect = self.row(label, first);
        segmented(self.ui, self.palette, rect, label, options, active)
    }

    fn switch(&mut self, label: &str, first: bool, on: &mut bool) {
        let rect = self.row(label, first);
        switch(self.ui, self.palette, rect, label, on);
    }

    fn slider(&mut self, label: &str, first: bool, value: &mut u16, range: (u16, u16, u16), unit: &str) {
        let rect = self.row(label, first);
        slider(self.ui, self.palette, rect, label, value, range, unit);
    }

    pub(crate) fn act(&mut self, action: SettingsAction) {
        *self.action = Some(action);
    }
}

fn appearance(page: &mut Page, config: &mut Config) {
    theme_tiles(page, &mut config.theme);
    page.slider(tr!("Text size", "Tamanho do texto"), true, &mut config.text_scale, (90, 150, 5), "%");
    let density = [Density::Compact, Density::Standard, Density::Comfortable];
    let at = density.iter().position(|d| *d == config.density).unwrap_or(1);
    if let Some(i) =
        page.segmented(tr!("Density", "Densidade"), false, &[(tr!("Compact", "Compacta"), None), (tr!("Default", "Padrão"), None), (tr!("Comfortable", "Confortável"), None)], at)
    {
        config.density = density[i];
    }
    let languages = [Language::Auto, Language::English, Language::Portuguese];
    let at = languages.iter().position(|l| *l == config.language).unwrap_or(0);
    let names = [(tr!("System", "Sistema"), None), ("English", None), ("Português", None)];
    if let Some(i) = page.segmented(tr!("Language", "Idioma"), false, &names, at) {
        config.language = languages[i];
    }
}

fn accessibility(page: &mut Page, config: &mut Config) {
    let scales = qk_core::config::UI_SCALES;
    let labels: Vec<String> = scales.iter().map(|s| format!("{s}%")).collect();
    let options: Vec<(&str, Option<Icon>)> = labels.iter().map(|l| (l.as_str(), None)).collect();
    let at = scales.iter().position(|s| *s == config.ui_scale).unwrap_or(0);
    if let Some(i) = page.segmented(tr!("Interface scale", "Escala da interface"), true, &options, at) {
        config.ui_scale = scales[i];
    }
    page.switch(tr!("High contrast", "Contraste alto"), false, &mut config.high_contrast);
    page.switch(tr!("Reduce motion", "Reduzir movimento"), false, &mut config.reduce_motion);
    page.switch(tr!("Always show the focus outline", "Contorno de foco sempre visível"), false, &mut config.focus_ring);
}

fn columns(page: &mut Page, config: &mut Config) {
    columns_sketch(page, config);
    let first = [FirstColumn::Place, FirstColumn::FillAbove];
    let at = first.iter().position(|f| *f == config.first_column).unwrap_or(0);
    if let Some(i) = page.segmented(
        tr!("First column", "Primeira coluna"),
        true,
        &[(tr!("Sidebar folder", "Pasta da barra lateral"), None), (tr!("Fill with the folders above", "Encher com as pastas acima"), None)],
        at,
    ) {
        config.first_column = first[i];
    }
    let counts = [2u8, 3, 4];
    let at = counts.iter().position(|c| *c == config.columns_on_screen).unwrap_or(1);
    if let Some(i) = page.segmented(tr!("Columns on screen", "Colunas na tela"), false, &[("2", None), ("3", None), ("4", None)], at) {
        config.columns_on_screen = counts[i];
    }
    page.slider(tr!("Minimum width", "Largura mínima"), false, &mut config.column_min_w, (160, 360, 10), " px");
    page.switch(tr!("Preview in its own column", "Prévia numa coluna própria"), false, &mut config.preview_column);
}

fn about(page: &mut Page, config: &mut Config) {
    let (font, color) = (page.palette.text_font(12.5), page.palette.text_secondary);
    let rect = page.row(tr!("Version", "Versão"), true);
    deco::label_right(page.ui, rect, env!("CARGO_PKG_VERSION"), font.clone(), color);
    let rect = page.row(tr!("License", "Licença"), false);
    deco::label_right(page.ui, rect, "GPL-3.0", font.clone(), color);
    let rect = page.row(tr!("Project page", "Página do projeto"), false);
    let address = qk_core::release::PROJECT.trim_start_matches("https://");
    if deco::web_link(page.ui, page.palette, rect, address, font, color).1 {
        page.act(SettingsAction::ProjectPage);
    }
    page.switch(tr!("Tell me when a new version is out", "Avisar quando sair versão nova"), false, &mut config.release_notice);
}

fn list(page: &mut Page, config: &mut Config) {
    list_preview(page, config);
    page.gap(14.0);
    list_columns(page, config);
    page.gap(18.0);
    let sizes = [FolderSize::Items, FolderSize::Bytes];
    let at = sizes.iter().position(|s| *s == config.folder_size).unwrap_or(0);
    if let Some(i) = page.segmented(tr!("Folder size", "Tamanho das pastas"), true, &[(tr!("Items", "Itens"), None), ("Bytes", None)], at) {
        config.folder_size = sizes[i];
    }
    let dates = [DateStyle::Relative, DateStyle::Full];
    let at = dates.iter().position(|d| *d == config.dates).unwrap_or(0);
    if let Some(i) = page.segmented(tr!("Dates", "Datas"), false, &[(tr!("Relative", "Relativas"), None), (tr!("Full", "Completas"), None)], at) {
        config.dates = dates[i];
    }
}

fn files(page: &mut Page, config: &mut Config) {
    let views = [ViewKind::Columns, ViewKind::List, ViewKind::Icons, ViewKind::Gallery];
    let at = views.iter().position(|v| *v == config.default_view).unwrap_or(0);
    if let Some(i) = page.segmented(
        tr!("Default view", "Vista padrão"),
        true,
        &[
            (tr!("Columns", "Colunas"), Some(Icon::Columns)),
            (tr!("List", "Lista"), Some(Icon::List)),
            (tr!("Icons", "Ícones"), Some(Icon::Grid)),
            (tr!("Gallery", "Galeria"), Some(Icon::Gallery)),
        ],
        at,
    ) {
        config.default_view = views[i];
    }
    let keys = [SortKey::Name, SortKey::Modified, SortKey::Created, SortKey::Size, SortKey::Kind];
    let at = keys.iter().position(|k| *k == config.sort).unwrap_or(0);
    if let Some(i) = page.segmented(
        tr!("Sort by", "Ordenar por"),
        false,
        &[(tr!("Name", "Nome"), None), (tr!("Modified", "Modificado"), None), (tr!("Created", "Criado"), None), (tr!("Size", "Tamanho"), None), (tr!("Type", "Tipo"), None)],
        at,
    ) {
        config.sort = keys[i];
    }
    page.switch(tr!("Folders first", "Pastas primeiro"), false, &mut config.folders_first);
    let rect = page.row(tr!("Hidden files", "Arquivos ocultos"), false);
    let left = switch(page.ui, page.palette, rect, tr!("Hidden files", "Arquivos ocultos"), &mut config.show_hidden);
    keys_left_of(page.ui, page.palette, left - 12.0, rect.center().y, &["Ctrl", "H"]);
    page.switch(tr!("Verify copies (BLAKE3)", "Verificar cópias (BLAKE3)"), false, &mut config.verify_copies);
    page.switch(tr!("Git status in lists", "Status do Git nas listas"), false, &mut config.git_badges);
}

fn index(page: &mut Page, config: &mut Config, view: &SettingsView) {
    let palette = page.palette;
    let row_h = palette.m.settings_list_row_h;
    let box_h = row_h * view.roots.len().max(1) as f32;
    let (frame, _) = page.ui.allocate_exact_size(vec2(page.width, box_h), Sense::hover());
    let radius = CornerRadius::same(palette.m.panel_radius);
    page.ui.painter().rect_filled(frame, radius, palette.sidebar);
    page.ui.painter().rect_stroke(
        frame,
        radius,
        Stroke::new(palette.m.rule, palette.separator),
        StrokeKind::Inside,
    );
    let home = qk_core::home();
    for (i, root) in view.roots.iter().enumerate() {
        let rect = Rect::from_min_size(
            pos2(frame.left(), frame.top() + i as f32 * row_h),
            vec2(frame.width(), row_h),
        );
        let response = page.ui.interact(rect, Id::unique(("quack-index-root", &root.path)), Sense::hover());
        if response.hovered() {
            page.ui.painter().rect_filled(
                rect.shrink(1.0),
                CornerRadius::same(palette.m.panel_radius - 1),
                palette.hover,
            );
        }
        if i > 0 {
            deco::rule(
                page.ui.painter(),
                pos2(rect.left(), rect.top() + 0.5),
                pos2(rect.right(), rect.top() + 0.5),
                palette.separator,
                palette,
            );
        }
        let icon = if root.path == home { Icon::House } else { Icon::Drive };
        paint(
            page.ui.painter(),
            Rect::from_center_size(pos2(rect.left() + 20.0, rect.center().y), Vec2::splat(15.0)),
            icon,
            palette.text_tertiary,
        );
        let remove = Rect::from_center_size(pos2(rect.right() - 21.0, rect.center().y), Vec2::splat(22.0));
        let mut right = remove.left() - 10.0;
        if response.hovered() || remove_hovered(page.ui, remove) {
            let clicked = deco::icon_button(
                page.ui,
                palette,
                remove,
                &format!("remove-root-{}", root.path.display()),
                Icon::Close,
                true,
            )
            .clicked();
            if clicked {
                page.act(SettingsAction::RemoveIndexRoot(root.path.clone()));
            }
        }
        if let Some(count) = root.count {
            let text = Rect::from_min_max(pos2(rect.left() + 36.0, rect.top()), pos2(right, rect.bottom()));
            let drawn = deco::label_right(
                page.ui,
                text,
                &status_bar::grouped(count.max(0) as usize),
                palette.text_font(12.0),
                palette.text_tertiary,
            );
            right = drawn.left() - 12.0;
        }
        let text = Rect::from_min_max(pos2(rect.left() + 36.0, rect.top()), pos2(right, rect.bottom()));
        deco::label_in(page.ui, text, &display_path(&root.path), palette.text_font(13.0), palette.text);
    }
    if view.roots.is_empty() {
        deco::label_in(
            page.ui,
            frame.shrink2(vec2(14.0, 0.0)),
            tr!("No folders", "Nenhuma pasta"),
            palette.text_font(13.0),
            palette.text_tertiary,
        );
    }
    page.gap(10.0);
    let (line, _) = page.ui.allocate_exact_size(vec2(page.width, palette.m.info_button_h), Sense::hover());
    if outline_button(page.ui, palette, line.min, tr!("Add folder", "Adicionar pasta"), Some(Icon::Plus), true) {
        page.act(SettingsAction::AddIndexRoot);
    }
    if !view.suggested_roots.is_empty() {
        page.gap(8.0);
        for disk in view.suggested_roots {
            let name = disk.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| disk.display().to_string());
            let (sline, _) = page.ui.allocate_exact_size(vec2(page.width, palette.m.info_button_h), Sense::hover());
            if outline_button(page.ui, palette, sline.min, &trf!("Index {name}", "Indexar {name}"), Some(Icon::Drive), true) {
                page.act(SettingsAction::AddIndexRootPath(disk.clone()));
            }
        }
    }

    page.gap(22.0);
    let (head, _) = page.ui.allocate_exact_size(vec2(page.width, 20.0), Sense::hover());
    deco::label_in(page.ui, head, tr!("Ignored folders", "Pastas ignoradas"), palette.medium_font(13.0), palette.text_secondary);
    page.gap(8.0);
    let ex_h = row_h * config.index_exclude.len().max(1) as f32;
    let (ex_frame, _) = page.ui.allocate_exact_size(vec2(page.width, ex_h), Sense::hover());
    page.ui.painter().rect_filled(ex_frame, radius, palette.sidebar);
    page.ui.painter().rect_stroke(
        ex_frame,
        radius,
        Stroke::new(palette.m.rule, palette.separator),
        StrokeKind::Inside,
    );
    for (i, rule) in config.index_exclude.iter().enumerate() {
        let rect = Rect::from_min_size(
            pos2(ex_frame.left(), ex_frame.top() + i as f32 * row_h),
            vec2(ex_frame.width(), row_h),
        );
        let response = page.ui.interact(rect, Id::unique(("quack-index-exclude", rule)), Sense::hover());
        if response.hovered() {
            page.ui.painter().rect_filled(
                rect.shrink(1.0),
                CornerRadius::same(palette.m.panel_radius - 1),
                palette.hover,
            );
        }
        if i > 0 {
            deco::rule(
                page.ui.painter(),
                pos2(rect.left(), rect.top() + 0.5),
                pos2(rect.right(), rect.top() + 0.5),
                palette.separator,
                palette,
            );
        }
        paint(
            page.ui.painter(),
            Rect::from_center_size(pos2(rect.left() + 20.0, rect.center().y), Vec2::splat(15.0)),
            Icon::Folder,
            palette.text_tertiary,
        );
        let remove = Rect::from_center_size(pos2(rect.right() - 21.0, rect.center().y), Vec2::splat(22.0));
        let right = remove.left() - 10.0;
        if response.hovered() || remove_hovered(page.ui, remove) {
            let clicked = deco::icon_button_labeled(
                page.ui,
                palette,
                remove,
                &format!("remove-exclude-{rule}"),
                &trf!("Remove {rule} from the ignore list", "Remover {rule} da lista de ignorados"),
                Icon::Close,
                true,
            )
            .clicked();
            if clicked {
                page.act(SettingsAction::RemoveIndexExclude(rule.clone()));
            }
        }
        let text = Rect::from_min_max(pos2(rect.left() + 36.0, rect.top()), pos2(right, rect.bottom()));
        deco::label_in(page.ui, text, rule, palette.text_font(13.0), palette.text);
    }
    if config.index_exclude.is_empty() {
        deco::label_in(
            page.ui,
            ex_frame.shrink2(vec2(14.0, 0.0)),
            tr!("None", "Nenhuma"),
            palette.text_font(13.0),
            palette.text_tertiary,
        );
    }
    page.gap(10.0);
    let (line, _) = page.ui.allocate_exact_size(vec2(page.width, palette.m.info_button_h), Sense::hover());
    if outline_button(page.ui, palette, line.min, tr!("Ignore folder", "Ignorar pasta"), Some(Icon::Plus), true) {
        page.act(SettingsAction::AddIndexExclude);
    }

    page.gap(22.0);
    page.switch(tr!("Hidden files in the index", "Arquivos ocultos no índice"), true, &mut config.index_hidden);

    let rect = page.row("", false);
    let building = matches!(view.index, IndexState::Building { .. });
    let reconstruir_w =
        deco::line(page.ui, tr!("Rebuild", "Reconstruir"), palette.medium_font(13.0), palette.text, 200.0).size().x + 26.0;
    let button = pos2(rect.right() - reconstruir_w, rect.center().y - palette.m.info_button_h * 0.5);
    if outline_button(page.ui, palette, button, tr!("Rebuild", "Reconstruir"), None, !building) {
        page.act(SettingsAction::Rebuild);
    }
    let state = Rect::from_min_max(rect.min, pos2(button.x - 12.0, rect.bottom()));
    match view.index {
        IndexState::Building { scanned } => {
            let bar = Rect::from_min_size(pos2(state.left(), state.center().y - 1.5), vec2(120.0, 3.0));
            status_bar::shuttle(page.ui.painter(), palette, bar, scanned);
            let text = Rect::from_min_max(pos2(bar.right() + 10.0, state.top()), state.max);
            let line = trf!("Building the index · {}", "Montando o índice · {}", status_bar::files(scanned));
            deco::label_in(page.ui, text, &line, palette.text_font(13.0), palette.text_secondary);
        }
        IndexState::Ready { total } => {
            let dot = pos2(state.left() + 3.0, state.center().y);
            page.ui.painter().circle_filled(dot, 6.0, palette.hover);
            page.ui.painter().circle_filled(dot, 3.0, palette.text);
            let text = Rect::from_min_max(pos2(state.left() + 14.0, state.top()), state.max);
            let line = trf!("Index ready · {}", "Índice pronto · {}", status_bar::files(total));
            deco::label_in(page.ui, text, &line, palette.text_font(13.0), palette.text_secondary);
        }
        IndexState::Failed => {
            deco::label_in(page.ui, state, tr!("The index failed", "O índice falhou"), palette.text_font(13.0), palette.danger);
        }
        IndexState::Unknown => {}
    }
}

fn remove_hovered(ui: &Ui, rect: Rect) -> bool {
    ui.rect_contains_pointer(rect)
}

/// `/home/ana` reads as itself; nothing is shortened.
fn display_path(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Every shortcut the app answers to, shared with input dispatch.
pub use qk_core::keybindings::SHORTCUTS;

fn egui_key_to_name(key: egui::Key) -> Option<String> {
    use egui::Key;
    let name = match key {
        Key::Space => "Space",
        Key::Enter => "Enter",
        Key::Tab => "Tab",
        Key::Backspace => "Backspace",
        Key::Delete => "Delete",
        Key::Insert => "Insert",
        Key::Home => "Home",
        Key::End => "End",
        Key::PageUp => "PageUp",
        Key::PageDown => "PageDown",
        Key::ArrowUp => "ArrowUp",
        Key::ArrowDown => "ArrowDown",
        Key::ArrowLeft => "ArrowLeft",
        Key::ArrowRight => "ArrowRight",
        Key::Comma => ",",
        Key::Period => ".",
        Key::Slash => "/",
        Key::Semicolon => ";",
        Key::Quote => "'",
        Key::OpenBracket => "[",
        Key::CloseBracket => "]",
        Key::Backslash => "\\",
        Key::Minus => "-",
        Key::Equals => "=",
        Key::Plus => "+",
        Key::Backtick => "`",
        Key::F1 => "F1",
        Key::F2 => "F2",
        Key::F3 => "F3",
        Key::F4 => "F4",
        Key::F5 => "F5",
        Key::F6 => "F6",
        Key::F7 => "F7",
        Key::F8 => "F8",
        Key::F9 => "F9",
        Key::F10 => "F10",
        Key::F11 => "F11",
        Key::F12 => "F12",
        Key::F13 => "F13",
        Key::F14 => "F14",
        Key::F15 => "F15",
        Key::F16 => "F16",
        Key::F17 => "F17",
        Key::F18 => "F18",
        Key::F19 => "F19",
        Key::F20 => "F20",
        Key::F21 => "F21",
        Key::F22 => "F22",
        Key::F23 => "F23",
        Key::F24 => "F24",
        Key::F25 => "F25",
        Key::F26 => "F26",
        Key::F27 => "F27",
        Key::F28 => "F28",
        Key::F29 => "F29",
        Key::F30 => "F30",
        Key::F31 => "F31",
        Key::F32 => "F32",
        Key::F33 => "F33",
        Key::F34 => "F34",
        Key::F35 => "F35",
        other => {
            let n = other.name();
            if n.len() == 1 && n.as_bytes()[0].is_ascii_alphanumeric() {
                return Some(n.to_ascii_uppercase());
            }
            return None;
        }
    };
    Some(name.to_string())
}

fn capturing_id(ctx: &egui::Context) -> Id {
    Id::unique(("quack-key-capture", ctx.viewport_id()))
}

/// Whether a shortcut is being recorded in this window: the app's own keys
/// stand back, or Ctrl+T would open a tab instead of being recorded.
pub fn capturing(ctx: &egui::Context) -> bool {
    let drawn: Option<u64> = ctx.data(|d| d.get_temp(capturing_id(ctx)));
    drawn.is_some_and(|frame| frame + 1 >= ctx.cumulative_frame_nr())
}

/// Says a recording field is on screen, waiting for its keys.
pub(crate) fn set_capturing(ctx: &egui::Context) {
    let (id, frame) = (capturing_id(ctx), ctx.cumulative_frame_nr());
    ctx.data_mut(|d| {
        d.insert_temp(id, frame);
    });
}

/// The key pressed this frame, taken from everything else. Ctrl+C, X and V
/// come from the window as copy, cut and paste, never as keys.
pub(crate) fn take_pressed(ctx: &egui::Context) -> Option<(egui::Key, egui::Modifiers)> {
    ctx.input_mut(|input| {
        let pressed = input.events.iter().find_map(|event| match event {
            egui::Event::Key { key, pressed: true, modifiers, .. } => Some((*key, *modifiers)),
            egui::Event::Copy => Some((egui::Key::C, egui::Modifiers::CTRL)),
            egui::Event::Cut => Some((egui::Key::X, egui::Modifiers::CTRL)),
            egui::Event::Paste(_) => Some((egui::Key::V, egui::Modifiers::CTRL)),
            _ => None,
        });
        if pressed.is_some() {
            use egui::Event::{Copy, Cut, Key, Paste};
            input.events.retain(|e| !matches!(e, Key { pressed: true, .. } | Copy | Cut | Paste(_)));
        }
        pressed
    })
}

/// What was pressed as a shortcut; `None` for a key no shortcut can have.
pub(crate) fn binding_of(key: egui::Key, mods: egui::Modifiers) -> Option<qk_core::keybindings::KeyBinding> {
    Some(qk_core::keybindings::KeyBinding {
        ctrl: mods.ctrl,
        shift: mods.shift,
        alt: mods.alt,
        super_key: mods.mac_cmd || mods.command && !mods.ctrl,
        key: egui_key_to_name(key)?,
    })
}

fn keyboard(page: &mut Page, config: &mut Config) {
    let palette = page.palette;
    let vp = page.ui.ctx().viewport_id();
    let edit_id = Id::unique(("quack-keybind-edit", vp));
    let conflict_id = Id::unique(("quack-keybind-conflict", vp));
    let mut editing: Option<(String, bool)> = page.ui.ctx().data(|d| d.get_temp(edit_id));
    let mut conflict_msg: Option<String> = page.ui.ctx().data(|d| d.get_temp(conflict_id));

    page.switch(tr!("Move with H, J, K and L", "Andar com H, J, K e L"), true, &mut config.vim_keys);
    page.gap(12.0);

    if !config.keybindings.is_empty() {
        let (line, _) = page.ui.allocate_exact_size(vec2(page.width, palette.m.info_button_h + 6.0), Sense::hover());
        if outline_button(page.ui, palette, line.min, tr!("Restore default", "Restaurar padrão"), None, true) {
            config.keybindings.clear();
            editing = None;
            conflict_msg = None;
        }
        page.gap(6.0);
    }

    for (i, (id, portuguese, keys)) in SHORTCUTS.iter().enumerate() {
        let (rect, _) =
            page.ui.allocate_exact_size(vec2(page.width, palette.m.settings_list_row_h), Sense::hover());
        if i == 0 {
            deco::rule(
                page.ui.painter(),
                pos2(rect.left(), rect.top() + 0.5),
                pos2(rect.right(), rect.top() + 0.5),
                palette.separator,
                palette,
            );
        }
        deco::rule(
            page.ui.painter(),
            pos2(rect.left(), rect.bottom() - 0.5),
            pos2(rect.right(), rect.bottom() - 0.5),
            palette.separator,
            palette,
        );
        let label = if qk_core::lang::pt() { portuguese } else { id };
        deco::label_in(page.ui, rect, label, palette.text_font(13.0), palette.text_secondary);

        let rebindable = qk_core::keybindings::is_rebindable(id);
        let default_binding = keys.join("+");
        let current = config.keybindings.get(*id).cloned().unwrap_or_else(|| default_binding.clone());
        let is_editing = rebindable && editing.as_ref().is_some_and(|(k, _)| k == *id);
        if is_editing {
            let skip_frame = editing.as_ref().is_some_and(|(_, fresh)| *fresh);
            set_capturing(page.ui.ctx());
            if skip_frame {
                editing = Some(((*id).to_string(), false));
            }
            let badge = Rect::from_min_size(pos2(rect.right() - 210.0, rect.center().y - 12.0), vec2(210.0, 24.0));
            let radius = CornerRadius::same(6);
            page.ui.painter().rect_filled(badge, radius, palette.selection);
            page.ui.painter().rect_stroke(badge, radius, Stroke::new(1.0, palette.separator_strong), StrokeKind::Inside);
            deco::label_center(page.ui, badge, tr!("Press the shortcut… (Esc cancels)", "Pressione o atalho… (Esc cancela)"), palette.text_font(11.5), palette.selection_text);

            if !skip_frame {
                let captured = take_pressed(page.ui.ctx());
                if let Some((key, mods)) = captured {
                    if key == egui::Key::Escape && mods.is_none() {
                        editing = None;
                        conflict_msg = None;
                    } else if key == egui::Key::Backspace && mods.is_none() {
                        config.keybindings.remove(*id);
                        editing = None;
                        conflict_msg = None;
                    } else if let Some(binding) = binding_of(key, mods) {
                        let normalized = binding.format();
                        let asking = qk_core::keybindings::Asking::Shortcut(id);
                        if qk_core::keybindings::taken_by(&binding, config, asking).is_some() {
                            conflict_msg = Some(trf!("“{normalized}” is already in use.", "Atalho “{normalized}” já está em uso."));
                        } else {
                            let default_norm = qk_core::keybindings::normalize(&default_binding);
                            if default_norm.as_deref() == Some(normalized.as_str()) {
                                config.keybindings.remove(*id);
                            } else {
                                config.keybindings.insert((*id).to_string(), normalized);
                            }
                            conflict_msg = None;
                            editing = None;
                        }
                    }
                }
            }
        } else {
            // As this language names the keys; a range ("Ctrl+1+…+4") is no chord and stays.
            let shown = qk_core::keybindings::normalize(&current).unwrap_or(current);
            let display_owned: Vec<String> = shown.split('+').map(|s| s.trim().to_string()).collect();
            let refs: Vec<&str> = display_owned.iter().map(String::as_str).collect();
            let left = keys_left_of(page.ui, palette, rect.right(), rect.center().y, &refs);
            if rebindable {
                let hit = Rect::from_min_max(pos2(left - 6.0, rect.top() + 2.0), pos2(rect.right(), rect.bottom() - 2.0));
                let resp = page.ui.interact(hit, Id::unique(("quack-keybind-row", vp, *id)), Sense::click());
                if resp.hovered() {
                    page.ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                }
                if resp.clicked() {
                    editing = Some(((*id).to_string(), true));
                    conflict_msg = None;
                }
            }
        }
    }
    if let Some(msg) = &conflict_msg {
        page.gap(8.0);
        let (r, _) = page.ui.allocate_exact_size(vec2(page.width, 20.0), Sense::hover());
        deco::label_in(page.ui, r, msg, palette.text_font(12.0), palette.danger);
    }
    page.ui.ctx().data_mut(|d| {
        match editing {
            Some(v) => {
                d.insert_temp(edit_id, v);
            }
            None => d.remove::<(String, bool)>(edit_id),
        }
        match conflict_msg {
            Some(v) => {
                d.insert_temp(conflict_id, v);
            }
            None => d.remove::<String>(conflict_id),
        }
    });
}

/// Keycaps ending at `right`, left to right as typed. Returns their left edge.
pub(crate) fn keys_left_of(ui: &Ui, palette: &Palette, right: f32, y: f32, keys: &[&str]) -> f32 {
    let mut x = right;
    for key in keys.iter().rev() {
        let drawn = deco::keycap(ui, palette, pos2(x, y), key, palette.text_tertiary);
        x = drawn.left() - 4.0;
    }
    x
}

/// The same keycaps starting at `left`.
pub(crate) fn keys_right_of(ui: &Ui, palette: &Palette, left: f32, y: f32, keys: &[&str], color: egui::Color32) {
    let mut x = left - 4.0;
    for key in keys {
        x += 4.0 + deco::keycap_width(ui, palette, key);
        deco::keycap(ui, palette, pos2(x, y), key, color);
    }
}

// --- controls ---------------------------------------------------------------

/// A segmented switch right-aligned in `row`; returns the index clicked.
fn segmented(
    ui: &Ui,
    palette: &Palette,
    row: Rect,
    salt: &str,
    options: &[(&str, Option<Icon>)],
    active: usize,
) -> Option<usize> {
    let font = palette.medium_font(13.0);
    let pad = 12.0;
    let widths: Vec<f32> = options
        .iter()
        .map(|(label, icon)| {
            let text = deco::line(ui, label, font.clone(), palette.text, 240.0).size().x;
            text + pad * 2.0 + if icon.is_some() { 21.0 } else { 0.0 }
        })
        .map(|w| w.max(36.0))
        .collect();
    let seg_h = palette.m.settings_seg_h;
    let outer_w = widths.iter().sum::<f32>() + 2.0 * (options.len() as f32 + 1.0);
    let outer =
        Rect::from_min_size(pos2(row.right() - outer_w, row.center().y - seg_h * 0.5), vec2(outer_w, seg_h));
    let painter = ui.painter();
    painter.rect_filled(outer, CornerRadius::same(9), palette.sidebar);
    painter.rect_stroke(
        outer,
        CornerRadius::same(9),
        Stroke::new(palette.m.rule, palette.separator),
        StrokeKind::Inside,
    );
    let mut x = outer.left() + 2.0;
    let mut clicked = None;
    for (index, ((label, icon), width)) in options.iter().zip(&widths).enumerate() {
        let rect = Rect::from_min_size(pos2(x, outer.top() + 2.0), vec2(*width, seg_h - 4.0));
        let response = ui.interact(rect, Id::unique(("quack-settings-seg", salt, index)), Sense::click());
        let on = index == active;
        if on {
            painter.add(deco::float_shadow(palette, 1, 2).as_shape(rect, CornerRadius::same(7)));
            painter.rect_filled(
                rect,
                CornerRadius::same(7),
                if palette.dark { palette.raised } else { palette.content },
            );
        }
        let color = if on {
            palette.text
        } else if response.hovered() {
            palette.text_secondary
        } else {
            palette.text_tertiary
        };
        match icon {
            Some(icon) => {
                let text_w = deco::line(ui, label, font.clone(), color, 240.0).size().x;
                let start = rect.center().x - (text_w + 21.0) * 0.5;
                paint(
                    painter,
                    Rect::from_center_size(pos2(start + 7.0, rect.center().y), Vec2::splat(14.0)),
                    *icon,
                    color,
                );
                deco::label_in(
                    ui,
                    Rect::from_min_max(pos2(start + 21.0, rect.top()), rect.max),
                    label,
                    font.clone(),
                    color,
                );
            }
            None => {
                deco::label_center(ui, rect, label, font.clone(), color);
            }
        }
        focus_ring(ui, palette, &response, rect, 7);
        if response.hovered() && !on {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        if response.clicked() && !on {
            clicked = Some(index);
        }
        x += width + 2.0;
    }
    clicked
}

/// An on/off switch right-aligned in `row`. Returns its left edge.
fn switch(ui: &Ui, palette: &Palette, row: Rect, salt: &str, on: &mut bool) -> f32 {
    let size = palette.m.settings_switch;
    let rect = Rect::from_min_size(
        pos2(row.right() - size[0], row.center().y - size[1] * 0.5),
        vec2(size[0], size[1]),
    );
    let response = ui.interact(rect.expand(4.0), Id::unique(("quack-settings-switch", salt)), Sense::click());
    if response.clicked() {
        *on = !*on;
    }
    let how_on = ui.ctx().animate_bool(response.id, *on);
    let painter = ui.painter();
    let radius = CornerRadius::same((size[1] * 0.5) as u8);
    let track = if *on { palette.primary_fill } else { palette.raised };
    painter.rect_filled(rect, radius, track);
    if !*on {
        painter.rect_stroke(
            rect,
            radius,
            Stroke::new(palette.m.rule, palette.separator_strong),
            StrokeKind::Inside,
        );
    }
    let knob_r = size[1] * 0.5 - 3.0;
    let x = egui::lerp((rect.left() + 3.0 + knob_r)..=(rect.right() - 3.0 - knob_r), how_on);
    painter.circle_filled(
        pos2(x, rect.center().y),
        knob_r,
        if *on { palette.primary_text } else { palette.text_tertiary },
    );
    focus_ring(ui, palette, &response, rect, (size[1] * 0.5) as u8);
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    rect.left()
}

/// A slider over `range` (least, most, step), its value written after it.
fn slider(
    ui: &Ui,
    palette: &Palette,
    row: Rect,
    salt: &str,
    value: &mut u16,
    range: (u16, u16, u16),
    unit: &str,
) {
    let (low, high, step) = range;
    let value_w = 52.0;
    let track_w = palette.m.settings_slider_w;
    let track = Rect::from_min_size(
        pos2(row.right() - value_w - 14.0 - track_w, row.center().y - 2.0),
        vec2(track_w, 4.0),
    );
    let hit = track.expand2(vec2(8.0, 10.0));
    let response = ui.interact(hit, Id::unique(("quack-settings-slider", salt)), Sense::click_and_drag());
    if response.dragged() || response.clicked() {
        if let Some(pointer) = response.interact_pointer_pos() {
            let t = ((pointer.x - track.left()) / track.width()).clamp(0.0, 1.0);
            let raw = low as f32 + t * (high - low) as f32;
            let snapped = ((raw / step as f32).round() as u16 * step).clamp(low, high);
            *value = snapped;
        }
    }
    if response.has_focus() {
        let (left, right) =
            ui.input(|i| (i.key_pressed(egui::Key::ArrowLeft), i.key_pressed(egui::Key::ArrowRight)));
        if left {
            *value = value.saturating_sub(step).max(low);
        }
        if right {
            *value = (*value + step).min(high);
        }
    }
    let t = (*value - low) as f32 / (high - low).max(1) as f32;
    let painter = ui.painter();
    painter.rect_filled(track, CornerRadius::same(2), palette.raised);
    let fill = Rect::from_min_max(track.min, pos2(track.left() + track.width() * t, track.bottom()));
    painter.rect_filled(fill, CornerRadius::same(2), palette.text_secondary);
    let knob = pos2(track.left() + track.width() * t, track.center().y);
    painter.circle_filled(knob + vec2(0.0, 1.0), 7.5, palette.paper.shadow);
    painter.circle_filled(knob, 7.0, palette.primary_fill);
    focus_ring(ui, palette, &response, Rect::from_center_size(knob, Vec2::splat(14.0)), 7);
    let text = Rect::from_min_max(pos2(row.right() - value_w, row.top()), row.max);
    deco::label_right(ui, text, &format!("{value}{unit}"), palette.text_font(13.0), palette.text_secondary);
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
}

/// An outlined button starting at `origin`. Returns true when clicked.
pub(crate) fn outline_button(
    ui: &Ui,
    palette: &Palette,
    origin: egui::Pos2,
    label: &str,
    icon: Option<Icon>,
    enabled: bool,
) -> bool {
    let font = palette.medium_font(13.0);
    let text_w = deco::line(ui, label, font.clone(), palette.text, 240.0).size().x;
    let icon_w = if icon.is_some() { 22.0 } else { 0.0 };
    let rect = Rect::from_min_size(origin, vec2(text_w + icon_w + 26.0, palette.m.info_button_h));
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let response = ui.interact(rect, Id::unique(("quack-settings-button", label)), sense);
    let painter = ui.painter();
    let radius = CornerRadius::same(8);
    if enabled && response.hovered() {
        painter.rect_filled(rect, radius, palette.raised);
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(palette.m.rule, palette.separator_strong),
        StrokeKind::Inside,
    );
    let color = if enabled { palette.text } else { palette.text_disabled };
    let mut x = rect.left() + 13.0;
    if let Some(icon) = icon {
        paint(
            painter,
            Rect::from_center_size(pos2(x + 7.0, rect.center().y), Vec2::splat(14.0)),
            icon,
            if enabled { palette.text_tertiary } else { color },
        );
        x += icon_w;
    }
    deco::label_in(ui, Rect::from_min_max(pos2(x, rect.top()), rect.max), label, font, color);
    focus_ring(ui, palette, &response, rect, 8);
    enabled && response.clicked()
}

/// The keyboard focus outline, drawn around a control the keys are on.
fn focus_ring(ui: &Ui, palette: &Palette, response: &egui::Response, rect: Rect, radius: u8) {
    if response.has_focus() && ui.memory(|m| m.focused() == Some(response.id)) {
        ui.painter().rect_stroke(
            rect.expand(2.0),
            CornerRadius::same(radius + 2),
            Stroke::new(1.5, palette.text),
            StrokeKind::Outside,
        );
    }
}

// --- pictures ---------------------------------------------------------------

/// Dark, Light and System as small windows; the picked one is ringed.
fn theme_tiles(page: &mut Page, theme: &mut ThemeChoice) {
    let palette = page.palette;
    let tile = palette.m.settings_tile;
    let (area, _) = page.ui.allocate_exact_size(vec2(page.width, tile[1] + 30.0), Sense::hover());
    let dark = crate::theme::Palette::new(true).at_scale(palette.ppp);
    let light = crate::theme::Palette::new(false).at_scale(palette.ppp);
    let choices =
        [(ThemeChoice::Dark, tr!("Dark", "Escuro")), (ThemeChoice::Light, tr!("Light", "Claro")), (ThemeChoice::System, tr!("System", "Sistema"))];
    for (i, (choice, label)) in choices.into_iter().enumerate() {
        let rect = Rect::from_min_size(
            pos2(area.left() + 4.0 + i as f32 * (tile[0] + 14.0), area.top() + 4.0),
            vec2(tile[0], tile[1]),
        );
        let response = page.ui.interact(
            rect.expand2(vec2(2.0, 24.0)),
            Id::unique(("quack-theme-tile", i)),
            Sense::click(),
        );
        let on = *theme == choice;
        let painter = page.ui.painter();
        match choice {
            ThemeChoice::Dark => mini_window(painter, rect, &dark),
            ThemeChoice::Light => mini_window(painter, rect, &light),
            ThemeChoice::System => diagonal_system_tile(page.ui.ctx(), painter, rect, &light, &dark),
        }
        let radius = CornerRadius::same(9);
        let border = if response.hovered() && !on { palette.text_tertiary } else { palette.separator_strong };
        painter.rect_stroke(rect, radius, Stroke::new(palette.m.rule, border), StrokeKind::Inside);
        if on {
            painter.rect_stroke(
                rect.expand(3.0),
                CornerRadius::same(12),
                Stroke::new(1.5, palette.text),
                StrokeKind::Inside,
            );
        }
        let label_rect =
            Rect::from_min_size(pos2(rect.left(), rect.bottom() + 8.0), vec2(rect.width(), 18.0));
        let (font, color) = if on {
            (palette.medium_font(13.0), palette.text)
        } else {
            (palette.text_font(13.0), palette.text_secondary)
        };
        deco::label_center(page.ui, label_rect, label, font, color);
        focus_ring(page.ui, palette, &response, rect, 9);
        if response.hovered() {
            page.ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        if response.clicked() {
            *theme = choice;
        }
    }
    page.gap(18.0);
}

/// A window in miniature: title strip, sidebar and content with text bars.
fn mini_window(painter: &egui::Painter, rect: Rect, look: &Palette) {
    let radius = CornerRadius::same(9);
    painter.rect_filled(rect, radius, look.content);
    let strip = Rect::from_min_size(rect.min, vec2(rect.width(), 12.0));
    painter.rect_filled(strip, CornerRadius { nw: 9, ne: 9, sw: 0, se: 0 }, look.chrome);
    let side = Rect::from_min_max(pos2(rect.left(), strip.bottom()), pos2(rect.left() + 38.0, rect.bottom()));
    painter.rect_filled(side, CornerRadius { nw: 0, ne: 0, sw: 9, se: 0 }, look.sidebar);
    painter.line_segment([side.right_top(), side.right_bottom()], Stroke::new(look.hairline(), look.separator));
    let bar = |x: f32, y: f32, w: f32, strong: bool| {
        painter.rect_filled(
            Rect::from_min_size(pos2(x, y), vec2(w, 4.0)),
            CornerRadius::same(2),
            if strong { look.text_tertiary } else { look.raised },
        );
    };
    for (i, w) in [22.0, 20.0, 20.0].iter().enumerate() {
        bar(side.left() + 6.0, side.top() + 8.0 + i as f32 * 9.0, *w, i == 0);
    }
    let content_w = rect.right() - side.right() - 16.0;
    for (i, f) in [0.7, 0.5, 0.62].iter().enumerate() {
        bar(side.right() + 8.0, side.top() + 8.0 + i as f32 * 10.0, content_w * f, i == 0);
    }
}

/// The System tile (light top-left, dark bottom-right) rendered once to a cached texture.
fn diagonal_system_tile(ctx: &egui::Context, painter: &egui::Painter, rect: Rect, light: &Palette, dark: &Palette) {
    let ppp = painter.pixels_per_point();
    let w_px = (rect.width() * ppp).round().max(1.0) as u32;
    let h_px = (rect.height() * ppp).round().max(1.0) as u32;
    let hex = |c: Color32| format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b());
    let key = (
        w_px,
        h_px,
        light.content.to_array(),
        light.chrome.to_array(),
        dark.content.to_array(),
        dark.chrome.to_array(),
    );
    let cache_id = Id::unique("quack-settings-system-tile");
    let cached = ctx.data(|d| {
        d.get_temp::<((u32, u32, [u8; 4], [u8; 4], [u8; 4], [u8; 4]), egui::TextureHandle)>(cache_id)
            .filter(|(k, _)| *k == key)
            .map(|(_, h)| h)
    });
    let tex = if let Some(handle) = cached {
        Some(handle)
    } else {
        let w = rect.width();
        let h = rect.height();
        let mini_svg = |look: &Palette| {
            let cw = (w - 38.0 - 16.0).max(0.0);
            format!(
                r#"<rect x="0" y="0" width="{w}" height="{h}" rx="9" fill="{content}"/>
                <rect x="0" y="0" width="{w}" height="12" fill="{chrome}"/>
                <rect x="0" y="12" width="38" height="{side_h}" fill="{sidebar}"/>
                <line x1="38" y1="12" x2="38" y2="{h}" stroke="{sep}" stroke-width="0.5"/>
                <rect x="6" y="20" width="22" height="4" rx="2" fill="{tert}"/>
                <rect x="6" y="29" width="20" height="4" rx="2" fill="{raised}"/>
                <rect x="6" y="38" width="20" height="4" rx="2" fill="{raised}"/>
                <rect x="46" y="20" width="{b0}" height="4" rx="2" fill="{tert}"/>
                <rect x="46" y="30" width="{b1}" height="4" rx="2" fill="{raised}"/>
                <rect x="46" y="40" width="{b2}" height="4" rx="2" fill="{raised}"/>"#,
                content = hex(look.content),
                chrome = hex(look.chrome),
                sidebar = hex(look.sidebar),
                side_h = (h - 12.0).max(0.0),
                sep = hex(look.separator),
                tert = hex(look.text_tertiary),
                raised = hex(look.raised),
                b0 = cw * 0.7,
                b1 = cw * 0.5,
                b2 = cw * 0.62,
            )
        };
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">
            <defs>
              <clipPath id="tile-r"><rect x="0" y="0" width="{w}" height="{h}" rx="9"/></clipPath>
              <clipPath id="tile-d"><polygon points="0,{h} {w},0 {w},{h}"/></clipPath>
            </defs>
            <g clip-path="url(#tile-r)">
              {light_body}
              <g clip-path="url(#tile-d)">{dark_body}</g>
            </g>
            </svg>"#,
            light_body = mini_svg(light),
            dark_body = mini_svg(dark),
        );
        let max = w_px.max(h_px);
        let loaded = qk_media::thumb::svg_data_without_fonts(svg.as_bytes(), max).map(|(img, _)| {
            let rgba = img.to_rgba8();
            ctx.load_texture(
                "quack-settings-system-tile",
                egui::ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw()),
                egui::TextureOptions::LINEAR,
            )
        });
        if let Some(ref handle) = loaded {
            ctx.data_mut(|d| d.insert_temp(cache_id, (key, handle.clone())));
        }
        loaded
    };
    if let Some(handle) = tex {
        painter.image(handle.id(), rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    } else {
        mini_window(painter, rect, light);
    }
}

/// Three columns drawn small, the way the options lay them out.
fn columns_sketch(page: &mut Page, config: &Config) {
    let palette = page.palette;
    let (frame, _) =
        page.ui.allocate_exact_size(vec2(page.width, palette.m.settings_sketch_h), Sense::hover());
    let painter = page.ui.painter();
    let radius = CornerRadius::same(palette.m.panel_radius);
    painter.rect_filled(frame, radius, palette.content);
    // The preview, when on, is one of the columns on screen.
    let count = config.columns_on_screen as usize;
    let w = frame.width() / count as f32;
    for i in 0..count {
        let col =
            Rect::from_min_size(pos2(frame.left() + i as f32 * w, frame.top()), vec2(w, frame.height()));
        let preview = config.preview_column && i + 1 == count;
        let fill = if preview { palette.content } else { palette.sidebar };
        let corners = CornerRadius {
            nw: if i == 0 { palette.m.panel_radius } else { 0 },
            sw: if i == 0 { palette.m.panel_radius } else { 0 },
            ne: if i + 1 == count { palette.m.panel_radius } else { 0 },
            se: if i + 1 == count { palette.m.panel_radius } else { 0 },
        };
        painter.rect_filled(col, corners, fill);
        if i + 1 < count {
            painter.line_segment(
                [col.right_top() + vec2(-0.5, 0.0), col.right_bottom() + vec2(-0.5, 0.0)],
                Stroke::new(palette.hairline(), palette.separator),
            );
        }
        if preview {
            let page_rect = Rect::from_center_size(col.center() - vec2(0.0, 10.0), vec2(40.0, 52.0));
            painter.rect_filled(page_rect, CornerRadius::same(3), palette.raised);
            painter.rect_filled(
                Rect::from_center_size(pos2(col.center().x, page_rect.bottom() + 14.0), vec2(w * 0.5, 6.0)),
                CornerRadius::same(3),
                palette.raised,
            );
            continue;
        }
        let widths = [0.72, 0.84, 0.54, 0.46, 0.84, 0.54];
        let selected = if i % 2 == 0 { 1 } else { 3 };
        for (row, f) in widths.iter().enumerate() {
            let y = col.top() + 14.0 + row as f32 * 15.0;
            if y + 8.0 > col.bottom() - 8.0 {
                break;
            }
            let bar = Rect::from_min_size(pos2(col.left() + 12.0, y), vec2((w - 24.0) * f, 7.0));
            if row == selected {
                let plate =
                    Rect::from_min_max(pos2(col.left() + 7.0, y - 4.0), pos2(col.right() - 7.0, y + 11.0));
                painter.rect_filled(plate, CornerRadius::same(5), palette.raised);
                painter.rect_filled(bar, CornerRadius::same(3), palette.text_tertiary);
            } else {
                painter.rect_filled(bar, CornerRadius::same(3), palette.selection);
            }
        }
    }
    painter.rect_stroke(frame, radius, Stroke::new(palette.m.rule, palette.separator), StrokeKind::Inside);
    page.gap(14.0);
}

/// Sample rows laid out with the chosen columns.
fn list_preview(page: &mut Page, config: &Config) {
    let palette = page.palette;
    let row_h = palette.m.settings_preview_row_h;
    let head_h = 30.0;
    let (frame, _) = page.ui.allocate_exact_size(vec2(page.width, head_h + row_h * 3.0), Sense::hover());
    let painter = page.ui.painter().clone();
    let radius = CornerRadius::same(palette.m.panel_radius);
    painter.rect_filled(frame, radius, palette.content);
    let head = Rect::from_min_size(frame.min, vec2(frame.width(), head_h));
    painter.rect_filled(
        head,
        CornerRadius { nw: palette.m.panel_radius, ne: palette.m.panel_radius, sw: 0, se: 0 },
        palette.sidebar,
    );

    // Name takes what is left after the shown columns, which share the rest.
    let shown: Vec<ListColumn> = config.list_columns.iter().copied().take(4).collect();
    let inner = frame.shrink2(vec2(14.0, 0.0));
    let name_w = if shown.is_empty() { inner.width() } else { inner.width() * 0.42 };
    let rest = (inner.width() - name_w) / shown.len().max(1) as f32;
    let samples = samples();
    deco::label_in(
        page.ui,
        Rect::from_min_max(pos2(inner.left(), head.top()), pos2(inner.left() + name_w - 10.0, head.bottom())),
        tr!("Name", "Nome"),
        palette.text_font(11.0),
        palette.text,
    );
    for (c, column) in shown.iter().enumerate() {
        let x = inner.left() + name_w + c as f32 * rest;
        deco::label_in(
            page.ui,
            Rect::from_min_max(pos2(x, head.top()), pos2(x + rest - 8.0, head.bottom())),
            column.label(),
            palette.text_font(11.0),
            palette.text_tertiary,
        );
    }
    painter.line_segment(
        [pos2(frame.left(), head.bottom() - 0.5), pos2(frame.right(), head.bottom() - 0.5)],
        Stroke::new(palette.m.rule, palette.separator),
    );
    for (r, sample) in samples.iter().enumerate() {
        let top = head.bottom() + r as f32 * row_h;
        let row = Rect::from_min_size(pos2(inner.left(), top), vec2(inner.width(), row_h));
        if r > 0 {
            painter.line_segment(
                [pos2(frame.left(), top + 0.5), pos2(frame.right(), top + 0.5)],
                Stroke::new(palette.m.rule, palette.separator),
            );
        }
        paint(
            &painter,
            Rect::from_center_size(pos2(row.left() + 7.0, row.center().y), Vec2::splat(13.0)),
            sample.icon,
            palette.text_tertiary,
        );
        let name = Rect::from_min_max(
            pos2(row.left() + 22.0, row.top()),
            pos2(row.left() + name_w - 10.0, row.bottom()),
        );
        deco::label_in(page.ui, name, sample.name, palette.text_font(12.5), palette.text);
        for (c, column) in shown.iter().enumerate() {
            let x = row.left() + name_w + c as f32 * rest;
            let cell = Rect::from_min_max(pos2(x, row.top()), pos2(x + rest - 8.0, row.bottom()));
            let value = sample.value(*column, config);
            if *column == ListColumn::Tags {
                let set = crate::tag_set::get(page.ui.ctx());
                let count = set.iter().count();
                let color = sample.tag.filter(|_| count > 0).and_then(|i| set.iter().nth(i % count));
                if let Some((_, color)) = color {
                    painter.circle_filled(pos2(cell.left() + 4.0, cell.center().y), 3.5, color);
                }
            } else {
                deco::label_in(page.ui, cell, &value, palette.text_font(12.5), palette.text_secondary);
            }
        }
    }
    painter.rect_stroke(frame, radius, Stroke::new(palette.m.rule, palette.separator), StrokeKind::Inside);
}

struct Sample {
    icon: Icon,
    name: &'static str,
    items: &'static str,
    bytes: &'static str,
    kind: &'static str,
    relative: &'static str,
    full: &'static str,
    duration: &'static str,
    dimensions: &'static str,
    /// Which of the user's tags it shows, by place in their list.
    tag: Option<usize>,
}

impl Sample {
    fn value(&self, column: ListColumn, config: &Config) -> String {
        let date = if config.dates == DateStyle::Relative { self.relative } else { self.full };
        match column {
            ListColumn::Added | ListColumn::Modified | ListColumn::Created | ListColumn::Accessed => {
                date.to_string()
            }
            ListColumn::Size if self.icon == Icon::Folder && config.folder_size == FolderSize::Bytes => {
                self.bytes.to_string()
            }
            ListColumn::Size => self.items.to_string(),
            ListColumn::Kind => self.kind.to_string(),
            ListColumn::Duration => self.duration.to_string(),
            ListColumn::Dimensions => self.dimensions.to_string(),
            ListColumn::Tags => String::new(),
        }
    }
}

/// The preview's three rows: a folder, a document and a picture.
fn samples() -> [Sample; 3] {
    [
        Sample {
            icon: Icon::Folder,
            name: tr!("October photos", "Criativos outubro"),
            items: tr!("48 items", "48 itens"),
            bytes: tr!("1.3 GB", "1,3 GB"),
            kind: tr!("Folder", "Pasta"),
            relative: tr!("Today, 14:20", "Hoje, 14:20"),
            full: tr!("2026-10-20 14:20", "20/10/2026 14:20"),
            duration: "",
            dimensions: "",
            tag: Some(1),
        },
        Sample {
            icon: Icon::File,
            name: tr!("november-campaign-brief.pdf", "briefing-campanha-novembro.pdf"),
            items: tr!("2.4 MB", "2,4 MB"),
            bytes: tr!("2.4 MB", "2,4 MB"),
            kind: "PDF",
            relative: tr!("Today, 11:48", "Hoje, 11:48"),
            full: tr!("2026-10-20 11:48", "20/10/2026 11:48"),
            duration: "",
            dimensions: "A4",
            tag: Some(4),
        },
        Sample {
            icon: Icon::Pictures,
            name: tr!("volume-08-cover.png", "capa-volume-08.png"),
            items: tr!("3.1 MB", "3,1 MB"),
            bytes: tr!("3.1 MB", "3,1 MB"),
            kind: tr!("PNG image", "Imagem PNG"),
            relative: tr!("Today, 09:15", "Hoje, 09:15"),
            full: tr!("2026-10-20 09:15", "20/10/2026 09:15"),
            duration: "",
            dimensions: "2400 × 3600",
            tag: None,
        },
    ]
}

/// Every column with a box to show it, in order; the shown ones can be
/// dragged by their grip to a new place.
fn list_columns(page: &mut Page, config: &mut Config) {
    let palette = page.palette;
    let row_h = palette.m.settings_list_row_h - 4.0;
    // Shown ones first, in their order; then the hidden, in the usual order.
    let mut order: Vec<ListColumn> = config.list_columns.clone();
    order.extend(ListColumn::ALL.iter().filter(|c| !config.list_columns.contains(c)));
    let total = order.len() + 1;
    let (frame, _) =
        page.ui.allocate_exact_size(vec2(page.width, row_h * total as f32 + 8.0), Sense::hover());
    let painter = page.ui.painter().clone();
    let radius = CornerRadius::same(palette.m.panel_radius);
    painter.rect_filled(frame, radius, palette.sidebar);
    painter.rect_stroke(frame, radius, Stroke::new(palette.m.rule, palette.separator), StrokeKind::Inside);
    let inner = frame.shrink(4.0);
    let row_at = |i: usize| {
        Rect::from_min_size(pos2(inner.left(), inner.top() + i as f32 * row_h), vec2(inner.width(), row_h))
    };

    // Name: always on, never moves.
    let name = row_at(0);
    checkbox(&painter, palette, pos2(name.left() + 32.0, name.center().y), true, true);
    deco::label_in(
        page.ui,
        Rect::from_min_max(pos2(name.left() + 50.0, name.top()), name.max),
        tr!("Name", "Nome"),
        palette.text_font(13.0),
        palette.text,
    );

    let drag_id = Id::unique("quack-list-column-drag");
    let shown = config.list_columns.len();
    let dragging: Option<usize> = page
        .ui
        .ctx()
        .data(|d| d.get_temp::<usize>(drag_id))
        .filter(|&i| i < shown && i < order.len());
    if dragging.is_none() {
        page.ui.ctx().data_mut(|d| d.remove::<usize>(drag_id));
    }
    let pointer_y = page.ui.ctx().pointer_interact_pos().map(|p| p.y);
    // Where a dragged column would land, among the shown ones.
    let landing = dragging.zip(pointer_y).map(|(_, y)| {
        (((y - inner.top()) / row_h - 1.0).round().max(0.0) as usize).min(shown.saturating_sub(1))
    });
    let mut toggled = None;
    let mut released = None;
    // While one is held, the others step aside to show where it would land.
    let slot = |i: usize| match (dragging, landing) {
        (Some(from), Some(to)) if i < shown => {
            let k = if i > from { i - 1 } else { i };
            if k >= to { k + 1 } else { k }
        }
        _ => i,
    };
    for (i, column) in order.iter().enumerate() {
        let rect = row_at(slot(i) + 1);
        let on = i < shown;
        let response = page.ui.interact(
            rect,
            Id::unique(("quack-list-column", *column as u8)),
            if on { Sense::click_and_drag() } else { Sense::click() },
        );
        let lifted = dragging == Some(i);
        if lifted {
            continue;
        }
        if response.hovered() {
            painter.rect_filled(rect, CornerRadius::same(7), palette.hover);
        }
        column_row(page.ui, &painter, palette, rect, *column, on);
        if response.drag_started() && on {
            page.ui.ctx().data_mut(|d| d.insert_temp(drag_id, i));
        }
        if response.clicked() {
            toggled = Some(*column);
        }
        if response.drag_stopped() && on {
            released = Some(i);
        }
        if on && response.hovered() {
            page.ui.ctx().set_cursor_icon(CursorIcon::Grab);
        } else if response.hovered() {
            page.ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
    }
    if let (Some(from), Some(y)) = (dragging, pointer_y) {
        let to = landing.unwrap_or(from);
        let layer = page.ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, drag_id));
        // The free slot, marked by a line along its top.
        let line_y = row_at(to + 1).top();
        layer.line_segment(
            [pos2(inner.left() + 6.0, line_y), pos2(inner.right() - 6.0, line_y)],
            Stroke::new(2.0, palette.text),
        );
        // Held a little off the pointer, so the row under it and the gap stay readable.
        let lifted = Rect::from_min_size(
            pos2(inner.left() + 10.0, y - row_h * 0.5 + 10.0),
            vec2(inner.width() - 6.0, row_h),
        );
        layer.add(deco::float_shadow(palette, 8, 20).as_shape(lifted, CornerRadius::same(7)));
        layer.rect_filled(lifted, CornerRadius::same(7), palette.raised);
        column_row(page.ui, &layer, palette, lifted, order[from], true);
        page.ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        if released.is_some() || !page.ui.ctx().input(|i| i.pointer.any_down()) {
            page.ui.ctx().data_mut(|d| d.remove::<usize>(drag_id));
            if to != from && from < config.list_columns.len() {
                let moved = config.list_columns.remove(from);
                config.list_columns.insert(to.min(config.list_columns.len()), moved);
            }
        }
    } else if dragging.is_some() && !page.ui.ctx().input(|i| i.pointer.any_down()) {
        page.ui.ctx().data_mut(|d| d.remove::<usize>(drag_id));
    }
    if let Some(column) = toggled {
        if let Some(at) = config.list_columns.iter().position(|c| *c == column) {
            config.list_columns.remove(at);
        } else {
            config.list_columns.push(column);
        }
    }
}

fn column_row(ui: &Ui, painter: &egui::Painter, palette: &Palette, rect: Rect, column: ListColumn, on: bool) {
    if on {
        paint(
            painter,
            Rect::from_center_size(pos2(rect.left() + 13.0, rect.center().y), Vec2::splat(14.0)),
            Icon::Grip,
            palette.text_tertiary,
        );
    }
    checkbox(painter, palette, pos2(rect.left() + 32.0, rect.center().y), on, false);
    let color = if on { palette.text } else { palette.text_tertiary };
    let sample = samples()[2].value(column, &Config::default());
    let text =
        Rect::from_min_max(pos2(rect.left() + 50.0, rect.top()), pos2(rect.right() - 12.0, rect.bottom()));
    // Nothing to show on the right: the name may use the whole row.
    // Painted through `painter`, so a lifted row carries its text on its layer.
    let sample_w = if sample.is_empty() {
        0.0
    } else {
        let galley = deco::line(ui, &sample, palette.text_font(12.0), palette.text_tertiary, text.width());
        let at = pos2(text.right() - galley.size().x, text.center().y - galley.size().y * 0.5);
        let width = galley.size().x + 8.0;
        painter.galley(at, galley, palette.text_tertiary);
        width
    };
    let galley = deco::line(ui, column.label(), palette.text_font(13.0), color, text.width() - sample_w);
    painter.galley(pos2(text.left(), text.center().y - galley.size().y * 0.5), galley, color);
}

/// A 15-point check box centred at `center`.
fn checkbox(painter: &egui::Painter, palette: &Palette, center: egui::Pos2, on: bool, locked: bool) {
    let rect = Rect::from_center_size(center, Vec2::splat(15.0));
    let radius = CornerRadius::same(4);
    if on {
        let fill = if locked { palette.text_tertiary } else { palette.text };
        painter.rect_filled(rect, radius, fill);
        paint(painter, rect.shrink(2.0), Icon::Check, palette.sidebar);
    } else {
        painter.rect_stroke(rect, radius, Stroke::new(palette.hairline(), palette.text_tertiary), StrokeKind::Inside);
    }
}
