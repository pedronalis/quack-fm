//! Menus: a file row, empty space and the toolbar's ⋯ button.
//!
//! The rows are drawn by hand: a stock egui menu would land with its own
//! spacing, font and hover plate. Popup frames come from the theme's visuals.

use egui::{CornerRadius, Rect, Response, Sense, Ui, Vec2, pos2, vec2};

use qk_core::actions::{Action, FileClass};
use qk_core::date_labels::DisplayDay;
use qk_core::group::GroupBy;
use qk_core::{Entry, SortKey, SortOrder, TagDef};

use crate::chrome::ViewMode;
use crate::deco;
use crate::icons::{Icon, paint};
use crate::theme::Palette;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuAction {
    ConnectServer,
    Open,
    OpenWith(String),
    OpenWithOther,
    QuickLook,
    NewFolder,
    /// A new folder with the selected items moved into it.
    NewFolderWith,
    Rename,
    MoveToTrash,
    DeletePermanently,
    Copy,
    Cut,
    Paste,
    Duplicate,
    Compress,
    Extract,
    CompressAs,
    CopyPath,
    OpenInTerminal,
    SortBy(SortKey),
    SetSortOrder(SortOrder),
    GroupBy(GroupBy),
    SetView(ViewMode),
    ToggleHidden,
    /// Two panes side by side, or one.
    ToggleSplit,
    /// What differs between the two panes' folders.
    ComparePanes,
    /// Equal files under the folder (the menu's folder, or the open one).
    FindDupes,
    /// One of Custom actions, by its place in the config.
    RunAction(usize),
    /// Settings › Actions.
    EditActions,
    NewTab,
    NewWindow,
    /// The tab in front leaves for a window of its own.
    MoveTabToWindow,
    DuplicateTab,
    TogglePinTab,
    CloseOtherTabs,
    CloseTabsRight,
    ReopenClosedTab,
    CloseTab,
    GoToPath,
    Refresh,
    Undo,
    Info,
    OpenInNewTab,
    FolderInfo,
    /// A tag, by id.
    ToggleTag(String),
    /// Open the new-tag editor; the tag it makes goes onto the selection.
    NewTag,
    /// Put the folder in the sidebar's Favorites, or take it out.
    AddFavorite,
    RemoveFavorite,
    /// A favorite's own icon (its name goes through `Rename`).
    ChangeIcon,
    Settings,
    /// Recents: the item's folder, with the item selected.
    RevealInFolder,
    /// Recents: out of the list until the item is opened again.
    HideFromRecent,
    DiskMount,
    DiskUnmount,
    DiskRename,
    DiskFormat,
    DiskCheck,
    DiskPowerOff,
    OpenInDisks,
    /// An `.iso`/`.img` opened as a disk.
    OpenAsDisk,
    /// An `.iso`/`.img` written onto a pendrive.
    WriteImage,
    Redo,
    /// The file, to a phone that reads the code on the screen.
    SendToPhone,
    /// A link to each selected item, next to it.
    CreateShortcut,
    NewTextFile,
    NewMarkdown,
    /// A copy of this file from the templates folder.
    NewFromTemplate(std::path::PathBuf),
    /// The templates folder itself, opened.
    OpenTemplates(std::path::PathBuf),
    /// A quick action on the item and the marked ones of its kind.
    Run(Action),
    /// "Extract pages…": asks which pages, then runs `Action::PdfExtract`.
    ExtractPages,
    /// Broken symlink: open inline target editor modal.
    EditSymlinkTarget,
    /// Broken symlink: copy the raw link target string.
    CopySymlinkTarget,
}

/// What a menu needs to know about the window to label its items.
#[derive(Clone, Copy, Debug)]
pub struct MenuContext {
    pub sort: SortKey,
    pub order: SortOrder,
    /// How the items are gathered; `None` where the view has no groups.
    pub group: Option<GroupBy>,
    pub view: ViewMode,
    pub show_hidden: bool,
    pub can_paste: bool,
    /// Items waiting in the clipboard, for "Paste 3 items".
    pub paste_count: usize,
    /// The items are Recents, not a folder: their own menu, none on empty space.
    pub recent: bool,
    /// An operation can be undone (journal is non-empty).
    pub can_undo: bool,
    /// An undone operation of this session waits to be done again.
    pub can_redo: bool,
    /// Two panes side by side.
    pub split: bool,
}

impl MenuContext {
    /// What each group of `entries` is headed by.
    pub(crate) fn headings(&self, entries: &[Entry], today: DisplayDay) -> Vec<(String, usize)> {
        qk_core::group::headings(entries, self.group.unwrap_or_default(), self.sort, today)
    }
}

/// The item a row menu is about.
#[derive(Clone, Copy, Debug)]
pub struct MenuTarget<'a> {
    pub is_dir: bool,
    pub broken_symlink: bool,
    pub path: &'a std::path::Path,
    /// The tag ids the item carries.
    pub tags: &'a [String],
    /// How many items the menu acts on; see [`target_count`].
    pub count: usize,
    /// Total number of marked items across all kinds (for "Copy path(s)").
    pub selected_count: usize,
}

/// How many items a row menu acts on: the marked ones of the clicked item's
/// kind when it is marked, otherwise just it. Asked only while the menu is open.
pub fn target_count(entries: &[Entry], marked: &std::collections::BTreeSet<usize>, index: usize) -> usize {
    if !marked.contains(&index) {
        return 1;
    }
    let class = |entry: &Entry| if entry.is_dir() { None } else { FileClass::of_path(&entry.path) };
    match entries.get(index).and_then(class) {
        Some(clicked) => marked.iter().filter(|&&i| entries.get(i).and_then(class) == Some(clicked)).count(),
        None => marked.len(),
    }
}

/// An `.iso` or `.img`: a disk in a file.
pub fn is_disk_image(path: &std::path::Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("iso") || e.eq_ignore_ascii_case("img"))
}

/// Menu for a file or a folder: folders get "nova aba" and a Tags submenu,
/// files a row of tag dots.
pub fn row_menu(ui: &mut Ui, palette: &Palette, _cx: MenuContext, target: MenuTarget) -> Option<MenuAction> {
    let mut picked = None;
    begin(ui, palette);

    let p = &mut picked;
    item(ui, palette, Some(Icon::Open), tr!("Open", "Abrir"), "Enter", true, MenuAction::Open, p);
    if target.is_dir {
        item(ui, palette, Some(Icon::Plus), tr!("Open in new tab", "Abrir em nova aba"), "Ctrl Enter", true, MenuAction::OpenInNewTab, p);
        if crate::favorite_set::contains(ui.ctx(), target.path) {
            item(ui, palette, Some(Icon::Star), tr!("Remove from favorites", "Remover dos favoritos"), "", true, MenuAction::RemoveFavorite, p);
        } else {
            item(ui, palette, Some(Icon::Star), tr!("Add to favorites", "Adicionar aos favoritos"), "", true, MenuAction::AddFavorite, p);
        }
        item(ui, palette, Some(Icon::Copy), tr!("Find duplicates", "Procurar duplicados"), "", true, MenuAction::FindDupes, p);
        actions_menu(ui, palette, target.path, true, p);
    } else {
        if is_disk_image(target.path) {
            item(ui, palette, Some(Icon::Mount), tr!("Open as disk", "Abrir como disco"), "", true, MenuAction::OpenAsDisk, p);
            item(ui, palette, Some(Icon::Drive), tr!("Write to USB drive…", "Gravar em pendrive…"), "", true, MenuAction::WriteImage, p);
        }
        open_with(ui, palette, target.path, p);
        actions_menu(ui, palette, target.path, false, p);
        item(ui, palette, Some(Icon::Expand), "Quick Look", tr!("Space", "Espaço"), true, MenuAction::QuickLook, p);
        quick_actions(ui, palette, target, p);
    }
    divider(ui, palette);
    item(ui, palette, Some(Icon::Pen), tr!("Rename", "Renomear"), "F2", true, MenuAction::Rename, p);
    item(ui, palette, Some(Icon::Copy), tr!("Copy", "Copiar"), "Ctrl C", true, MenuAction::Copy, p);
    item(ui, palette, Some(Icon::Copy), tr!("Duplicate", "Duplicar"), "Ctrl D", true, MenuAction::Duplicate, p);
    item(ui, palette, Some(Icon::Shortcut), tr!("Create link", "Criar atalho"), "Ctrl Shift M", true, MenuAction::CreateShortcut, p);
    item(ui, palette, Some(Icon::Archive), tr!("Compress", "Compactar"), "", true, MenuAction::Compress, p);
    if !target.is_dir && qk_core::archives::can_extract(target.path) {
        item(ui, palette, Some(Icon::Archive), tr!("Extract", "Extrair"), "", true, MenuAction::Extract, p);
    }
    item(ui, palette, Some(Icon::Archive), tr!("Compress as…", "Compactar como…"), "", true, MenuAction::CompressAs, p);
    item(ui, palette, Some(Icon::FolderPlus), tr!("Group into folder", "Agrupar em pasta"), "Ctrl Alt N", true, MenuAction::NewFolderWith, p);
    item(ui, palette, Some(Icon::Cut), tr!("Cut", "Recortar"), "Ctrl X", true, MenuAction::Cut, p);
    let copy_path = if target.selected_count.max(target.count) > 1 { tr!("Copy paths", "Copiar caminhos") } else { tr!("Copy path", "Copiar caminho") };
    item(ui, palette, Some(Icon::Copy), copy_path, "", true, MenuAction::CopyPath, p);
    divider(ui, palette);
    if target.is_dir {
        let tags = submenu_item(ui, palette, Icon::Tag, "Tags");
        egui::containers::menu::SubMenu::new().show(ui, &tags, |ui| tag_list(ui, palette, target.tags, p));
    } else {
        tag_dots(ui, palette, target.tags, p);
    }
    divider(ui, palette);
    item(ui, palette, Some(Icon::Info), tr!("Info", "Informações"), "Ctrl I", true, MenuAction::Info, p);
    if target.broken_symlink {
        item(ui, palette, Some(Icon::Shortcut), tr!("Edit link target", "Editar destino do link"), "", true, MenuAction::EditSymlinkTarget, p);
        item(ui, palette, Some(Icon::Copy), tr!("Copy target", "Copiar destino"), "", true, MenuAction::CopySymlinkTarget, p);
        item(ui, palette, Some(Icon::Trash), tr!("Remove broken link", "Remover link quebrado"), "Del", true, MenuAction::MoveToTrash, p);
    } else {
        item(ui, palette, Some(Icon::Trash), tr!("Move to Trash", "Mover para a Lixeira"), "Del", true, MenuAction::MoveToTrash, p);
    }

    picked
}

/// Menu for an item in Recents: it opens, shows where it lives, copies,
/// leaves the list or goes to the trash. Nothing that renames or files it.
pub fn recent_menu(ui: &mut Ui, palette: &Palette, _cx: MenuContext, target: MenuTarget) -> Option<MenuAction> {
    let mut picked = None;
    begin(ui, palette);

    let p = &mut picked;
    item(ui, palette, Some(Icon::Open), tr!("Open", "Abrir"), "Enter", true, MenuAction::Open, p);
    if !target.is_dir {
        open_with(ui, palette, target.path, p);
        item(ui, palette, Some(Icon::Expand), "Quick Look", tr!("Space", "Espaço"), true, MenuAction::QuickLook, p);
    }
    item(ui, palette, Some(Icon::Folder), tr!("Open containing folder", "Abrir pasta do arquivo"), "", true, MenuAction::RevealInFolder, p);
    item(ui, palette, Some(Icon::Copy), tr!("Copy", "Copiar"), "Ctrl C", true, MenuAction::Copy, p);
    item(ui, palette, Some(Icon::Copy), tr!("Copy path", "Copiar caminho"), "", true, MenuAction::CopyPath, p);
    divider(ui, palette);
    item(ui, palette, Some(Icon::Close), tr!("Hide from Recents", "Ocultar dos recentes"), "", true, MenuAction::HideFromRecent, p);
    item(ui, palette, Some(Icon::Trash), tr!("Move to Trash", "Mover para a Lixeira"), "Del", true, MenuAction::MoveToTrash, p);

    picked
}

/// "Open with" and its submenu: the file's apps, then any other.
fn open_with(ui: &mut Ui, palette: &Palette, path: &std::path::Path, p: &mut Option<MenuAction>) {
    let apps = crate::app_picker::menu_apps(ui.ctx(), path);
    let open_with = submenu_item(ui, palette, Icon::Open, tr!("Open with", "Abrir com"));
    egui::containers::menu::SubMenu::new().show(ui, &open_with, |ui| {
        begin(ui, palette);
        if let Some(apps) = &apps {
            for (index, app) in apps.iter().take(6).enumerate() {
                let picked = app_item(ui, palette, app, if index == 0 { tr!("Default", "Padrão") } else { "" });
                if picked {
                    *p = Some(MenuAction::OpenWith(app.id.clone()));
                }
            }
            if !apps.is_empty() { divider(ui, palette); }
        } else {
            item(ui, palette, None, tr!("Loading…", "Carregando…"), "", false, MenuAction::OpenWithOther, p);
        }
        item(ui, palette, None, tr!("Other app…", "Outro aplicativo…"), "", true, MenuAction::OpenWithOther, p);
    });
}

/// "Send to phone", between "Convert to" and "More actions" for a picture, a video, a
/// sound or a PDF.
fn quick_actions(ui: &mut Ui, palette: &Palette, target: MenuTarget, p: &mut Option<MenuAction>) {
    // One file at a time: a phone downloads what one address leads to.
    let phone = |ui: &mut Ui, p: &mut Option<MenuAction>| {
        if target.selected_count.max(target.count) <= 1 {
            item(ui, palette, Some(Icon::Phone), tr!("Send to phone", "Enviar para o celular"), "", !target.broken_symlink, MenuAction::SendToPhone, p);
        }
    };
    let Some(class) = FileClass::of_path(target.path) else {
        if target.selected_count.max(target.count) <= 1 {
            divider(ui, palette);
            phone(ui, p);
        }
        return;
    };
    let offer = qk_core::actions::menu(class, &qk_core::actions::lower_ext(target.path), target.count, qk_core::actions::transcribes());
    divider(ui, palette);
    for (icon, label, groups) in [(Icon::Convert, tr!("Convert to", "Converter para"), &offer.convert), (Icon::Wand, tr!("More actions", "Mais ações"), &offer.more)] {
        if icon == Icon::Wand {
            phone(ui, p);
        }
        let row = submenu_item(ui, palette, icon, label);
        egui::containers::menu::SubMenu::new().show(ui, &row, |ui| {
            begin(ui, palette);
            for (index, group) in groups.iter().enumerate() {
                if index > 0 {
                    divider(ui, palette);
                }
                for action in group {
                    let picked = match action {
                        Action::PdfExtract(_) => MenuAction::ExtractPages,
                        other => MenuAction::Run(other.clone()),
                    };
                    item(ui, palette, None, &action.label(class, target.count), "", true, picked, p);
                }
            }
        });
    }
}

/// How many dots fit in a menu's row; the rest live in "All tags".
const MAX_DOTS: usize = 9;

/// "Tags" and a dot per tag (up to [`MAX_DOTS`]), then a "+" for a new one;
/// a ring marks the ones the file already has. With more tags than dots, a
/// "All tags" submenu follows with every one of them.
pub(crate) fn tag_dots(ui: &mut Ui, palette: &Palette, tags: &[String], picked: &mut Option<MenuAction>) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 50.0), Sense::hover());
    let label = Rect::from_min_size(pos2(rect.left() + 10.0, rect.top() + 2.0), vec2(120.0, 20.0));
    deco::label_in(ui, label, "Tags", palette.label_font(), palette.text_tertiary);
    let set = crate::tag_set::get(ui.ctx());
    let center = |index: usize| pos2(rect.left() + 16.0 + index as f32 * 21.0, rect.top() + 34.0);
    let mut shown = 0;
    for (index, (tag, color)) in set.iter().take(MAX_DOTS).enumerate() {
        let center = center(index);
        let hit = Rect::from_center_size(center, Vec2::splat(18.0));
        let response = ui
            .interact(hit, ui.scope_id().with(("quack-tag-dot", &tag.id)), Sense::click())
            .on_hover_text(&tag.name);
        ui.painter().circle_filled(center, 5.5, color);
        if tags.contains(&tag.id) || response.hovered() {
            ui.painter().circle_stroke(center, 8.0, egui::Stroke::new(1.2, color));
        }
        if response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if response.clicked() {
            *picked = Some(MenuAction::ToggleTag(tag.id.clone()));
            ui.close();
        }
        shown = index + 1;
    }

    if set.len() < qk_core::tags::MAX_TAGS {
        let center = center(shown);
        let hit = Rect::from_center_size(center, Vec2::splat(18.0));
        let response = ui.interact(hit, ui.scope_id().with("quack-tag-new"), Sense::click()).on_hover_text(tr!("New tag", "Nova tag"));
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tr!("New tag", "Nova tag")));
        let color = if response.hovered() { palette.text } else { palette.text_tertiary };
        ui.painter().circle_stroke(center, 5.5, egui::Stroke::new(1.2, color));
        paint(ui.painter(), Rect::from_center_size(center, Vec2::splat(9.0)), Icon::Plus, color);
        if response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if response.clicked() {
            *picked = Some(MenuAction::NewTag);
            ui.close();
        }
    }

    if set.len() > MAX_DOTS {
        let all = submenu_item(ui, palette, Icon::Tag, tr!("All tags", "Todas as tags"));
        egui::containers::menu::SubMenu::new().show(ui, &all, |ui| tag_list(ui, palette, tags, picked));
    }
}

/// Every tag with a check on the ones the item carries, then "New tag…".
fn tag_list(ui: &mut Ui, palette: &Palette, tags: &[String], picked: &mut Option<MenuAction>) {
    begin(ui, palette);
    let set = crate::tag_set::get(ui.ctx());
    for (tag, color) in set.iter() {
        tag_item(ui, palette, tag, color, tags.contains(&tag.id), picked);
    }
    if set.len() < qk_core::tags::MAX_TAGS {
        if !set.is_empty() {
            divider(ui, palette);
        }
        item(ui, palette, Some(Icon::Plus), tr!("New tag…", "Nova tag…"), "", true, MenuAction::NewTag, picked);
    }
}

/// A row in the Tags submenu: check, dot, tag name.
fn tag_item(
    ui: &mut Ui,
    palette: &Palette,
    tag: &TagDef,
    color: egui::Color32,
    on: bool,
    picked: &mut Option<MenuAction>,
) {
    let (response, rect) = row(ui, palette, on.then_some(Icon::Check), "", true);
    ui.painter().circle_filled(pos2(rect.left() + 38.0, rect.center().y), 4.0, color);
    let text = Rect::from_min_max(pos2(rect.left() + 52.0, rect.top()), pos2(rect.right() - 10.0, rect.bottom()));
    deco::label_in(ui, text, &tag.name, palette.text_font(13.0), palette.text);
    if response.clicked() {
        *picked = Some(MenuAction::ToggleTag(tag.id.clone()));
        ui.close();
    }
}

fn actions_key() -> egui::Id {
    egui::Id::unique("quack-user-actions")
}

/// The user's actions, set by the app whenever the config changes.
pub fn set_actions(ctx: &egui::Context, actions: &[qk_core::exec::UserAction]) {
    ctx.data_mut(|d| d.insert_temp(actions_key(), std::sync::Arc::new(actions.to_vec())));
}

/// Whether an action for `kinds` is offered on this item.
pub fn offered(kinds: qk_core::exec::ActionKinds, path: &std::path::Path, is_dir: bool) -> bool {
    use qk_core::exec::ActionKinds;
    use qk_index::{KindFilter, SearchFilter};
    let kind = match kinds {
        ActionKinds::All => return true,
        ActionKinds::Folders => return is_dir,
        ActionKinds::Images => KindFilter::Images,
        ActionKinds::Videos => KindFilter::Videos,
    };
    let entry_kind = if is_dir { qk_core::EntryKind::Dir } else { qk_core::EntryKind::File };
    SearchFilter { kind: Some(kind), ..Default::default() }.accepts(path, entry_kind, 0, None)
}

/// Actions ›: the actions for this kind of item, then Edit actions….
fn actions_menu(ui: &mut Ui, palette: &Palette, path: &std::path::Path, is_dir: bool, p: &mut Option<MenuAction>) {
    let actions: std::sync::Arc<Vec<qk_core::exec::UserAction>> =
        ui.ctx().data(|d| d.get_temp(actions_key())).unwrap_or_default();
    let button = submenu_item(ui, palette, Icon::Terminal, tr!("Custom actions", "Ações próprias"));
    egui::containers::menu::SubMenu::new().show(ui, &button, |ui| {
        begin(ui, palette);
        let mut any = false;
        for (index, action) in actions.iter().enumerate().filter(|(_, a)| offered(a.kinds, path, is_dir)) {
            let keys = action.shortcut.as_deref().and_then(qk_core::keybindings::normalize).unwrap_or_default();
            item(ui, palette, None, &action.name, &keys.replace('+', " "), true, MenuAction::RunAction(index), p);
            any = true;
        }
        if any {
            divider(ui, palette);
        }
        item(ui, palette, None, tr!("Edit actions…", "Editar ações…"), "", true, MenuAction::EditActions, p);
    });
}

/// Menu for a favorite in the sidebar. Change icon and Rename both open
/// the favorite's popover.
pub fn favorite_menu(ui: &mut Ui, palette: &Palette) -> Option<MenuAction> {
    let mut picked = None;
    begin(ui, palette);
    let p = &mut picked;
    item(ui, palette, Some(Icon::Plus), tr!("Open in new tab", "Abrir em nova aba"), "", true, MenuAction::OpenInNewTab, p);
    item(ui, palette, Some(Icon::Terminal), tr!("Open in terminal", "Abrir no terminal"), "", true, MenuAction::OpenInTerminal, p);
    divider(ui, palette);
    item(ui, palette, Some(Icon::Star), tr!("Change icon", "Trocar ícone"), "", true, MenuAction::ChangeIcon, p);
    item(ui, palette, Some(Icon::Pen), tr!("Rename", "Renomear"), "", true, MenuAction::Rename, p);
    divider(ui, palette);
    item(ui, palette, Some(Icon::Trash), tr!("Remove from favorites", "Remover dos favoritos"), "", true, MenuAction::RemoveFavorite, p);
    picked
}

/// Menu for a disk in the sidebar. Only a disk the system does not keep for
/// itself (`external`) can be renamed or switched off; a mounted one is
/// unmounted here only when it can be taken out (`ejectable`).
pub fn disk_menu(ui: &mut Ui, palette: &Palette, disk: &crate::DiskView) -> Option<MenuAction> {
    let crate::DiskView { mounted, ejectable, external, locked, read_only, .. } = *disk;
    let mut picked = None;
    begin(ui, palette);
    let p = &mut picked;
    let mut first = true;
    let mut section = |ui: &mut Ui| {
        if !std::mem::take(&mut first) {
            divider(ui, palette);
        }
    };
    let has_fs = disk.fstype.is_some();
    if locked {
        section(ui);
        item(ui, palette, Some(Icon::Lock), tr!("Unlock…", "Desbloquear…"), "", true, MenuAction::DiskMount, p);
    } else if !mounted && has_fs {
        section(ui);
        item(ui, palette, Some(Icon::Mount), tr!("Mount", "Montar"), "", true, MenuAction::DiskMount, p);
    } else if mounted && ejectable {
        section(ui);
        item(ui, palette, Some(Icon::Eject), tr!("Unmount", "Desmontar"), "", true, MenuAction::DiskUnmount, p);
    }
    if external {
        section(ui);
        // A locked or unformatted disk shows no filesystem to rename or check;
        // formatting still erases it. A read-only one takes none of the three.
        if has_fs && !locked && !read_only {
            item(ui, palette, Some(Icon::Pen), tr!("Rename disk…", "Renomear disco…"), "", true, MenuAction::DiskRename, p);
        }
        if !read_only {
            item(ui, palette, Some(Icon::Drive), tr!("Format…", "Formatar…"), "", true, MenuAction::DiskFormat, p);
        }
        if has_fs && !locked && !read_only {
            item(ui, palette, Some(Icon::Check), tr!("Check and repair…", "Verificar e reparar…"), "", true, MenuAction::DiskCheck, p);
        }
        section(ui);
        item(ui, palette, Some(Icon::Plug), tr!("Safely remove", "Desligar com segurança"), "", true, MenuAction::DiskPowerOff, p);
    }
    section(ui);
    item(ui, palette, Some(Icon::Open), tr!("Open in Disks", "Abrir no Discos"), "", true, MenuAction::OpenInDisks, p);
    picked
}

/// Menu for empty space in the content area.
pub fn background_menu(ui: &mut Ui, palette: &Palette, cx: MenuContext) -> Option<MenuAction> {
    let mut picked = None;
    begin(ui, palette);

    let p = &mut picked;
    item(ui, palette, Some(Icon::FolderPlus), tr!("New folder", "Nova pasta"), "Ctrl Shift N", true, MenuAction::NewFolder, p);
    let new_file = submenu_item(ui, palette, Icon::File, tr!("New file", "Novo arquivo"));
    egui::containers::menu::SubMenu::new().show(ui, &new_file, |ui| new_file_menu(ui, palette, p));
    let paste = match cx.paste_count {
        0 | 1 => tr!("Paste", "Colar").to_string(),
        n => trf!("Paste {n} items", "Colar {n} itens"),
    };
    item(ui, palette, Some(Icon::Paste), &paste, "Ctrl V", cx.can_paste, MenuAction::Paste, p);
    divider(ui, palette);
    item(ui, palette, Some(Icon::Restore), tr!("Undo", "Desfazer"), "Ctrl Z", cx.can_undo, MenuAction::Undo, p);
    item(ui, palette, Some(Icon::Redo), tr!("Redo", "Refazer"), "Ctrl Shift Z", cx.can_redo, MenuAction::Redo, p);
    divider(ui, palette);
    let sort = submenu_item(ui, palette, Icon::Sort, tr!("Sort by", "Ordenar por"));
    egui::containers::menu::SubMenu::new().show(ui, &sort, |ui| {
        begin(ui, palette);
        sort_items(ui, palette, (cx.sort, cx.order, cx.group), p);
    });
    let view = submenu_item(ui, palette, Icon::Grid, tr!("View", "Visualização"));
    egui::containers::menu::SubMenu::new().show(ui, &view, |ui| {
        begin(ui, palette);
        for (mode, label) in [
            (ViewMode::Columns, tr!("Columns", "Colunas")),
            (ViewMode::List, tr!("List", "Lista")),
            (ViewMode::Icons, tr!("Icons", "Ícones")),
            (ViewMode::Gallery, tr!("Gallery", "Galeria")),
        ] {
            let mark = (cx.view == mode).then_some(Icon::Check);
            item(ui, palette, mark, label, "", true, MenuAction::SetView(mode), p);
        }
        divider(ui, palette);
        item(ui, palette, cx.split.then_some(Icon::Check), tr!("Two panes", "Dois painéis"), "F3", true, MenuAction::ToggleSplit, p);
    });
    if cx.split {
        item(ui, palette, Some(Icon::Columns), tr!("Compare panes", "Comparar painéis"), "", true, MenuAction::ComparePanes, p);
    }
    item(ui, palette, Some(Icon::Copy), tr!("Find duplicates", "Procurar duplicados"), "", true, MenuAction::FindDupes, p);
    let hidden = cx.show_hidden.then_some(Icon::Check);
    item(ui, palette, hidden, tr!("Show hidden files", "Mostrar ocultos"), "Ctrl H", true, MenuAction::ToggleHidden, p);
    divider(ui, palette);
    item(ui, palette, Some(Icon::Forward), tr!("Connect to server…", "Conectar a servidor…"), "Ctrl K", true, MenuAction::ConnectServer, p);
    item(ui, palette, Some(Icon::Terminal), tr!("Open in terminal", "Abrir no terminal"), "", true, MenuAction::OpenInTerminal, p);
    item(ui, palette, Some(Icon::Copy), tr!("Copy path", "Copiar caminho"), "", true, MenuAction::CopyPath, p);
    item(ui, palette, Some(Icon::Info), tr!("Folder info", "Informações da pasta"), "Ctrl I", true, MenuAction::FolderInfo, p);

    picked
}

/// "New file ›": plain kinds, then the templates folder's files.
fn new_file_menu(ui: &mut Ui, palette: &Palette, p: &mut Option<MenuAction>) {
    begin(ui, palette);
    item(ui, palette, Some(Icon::Documents), tr!("Text document", "Documento de texto"), "", true, MenuAction::NewTextFile, p);
    item(ui, palette, Some(Icon::File), "Markdown", "", true, MenuAction::NewMarkdown, p);
    let Some(templates) = templates(ui.ctx()) else { return };
    let Some(templates) = templates.as_ref() else { return };
    if !templates.files.is_empty() {
        divider(ui, palette);
        section_label(ui, palette, tr!("Templates", "Modelos"));
        for file in templates.files.iter().take(12) {
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            item(ui, palette, Some(Icon::Documents), &name, "", true, MenuAction::NewFromTemplate(file.clone()), p);
        }
    }
    divider(ui, palette);
    item(ui, palette, Some(Icon::Folder), tr!("Open Templates folder", "Abrir pasta Modelos"), "", true, MenuAction::OpenTemplates(templates.dir.clone()), p);
}

/// The templates folder and its files, read by a worker for the menu.
#[derive(Clone, Debug, Default)]
pub struct Templates {
    pub dir: std::path::PathBuf,
    pub files: Vec<std::path::PathBuf>,
}

#[derive(Clone, Default)]
struct TemplateCache {
    /// `None` inside: there is no templates folder.
    ready: Option<(std::sync::Arc<Option<Templates>>, std::time::Instant)>,
    wanted: bool,
    pending: bool,
}

fn templates_key() -> egui::Id {
    egui::Id::unique("quack-templates")
}

/// What the menu shows; asks for a fresh read when the last is old.
fn templates(ctx: &egui::Context) -> Option<std::sync::Arc<Option<Templates>>> {
    ctx.data_mut(|data| {
        let cache = data.get_temp_mut_or_default::<TemplateCache>(templates_key());
        let stale = cache.ready.as_ref().is_none_or(|(_, at)| at.elapsed() > std::time::Duration::from_secs(5));
        if stale && !cache.pending {
            cache.pending = true;
            cache.wanted = true;
        }
        cache.ready.as_ref().map(|(templates, _)| templates.clone())
    })
}

/// True once per read the menu asked for; the app sends it to a worker.
pub fn take_templates_wanted(ctx: &egui::Context) -> bool {
    ctx.data_mut(|data| std::mem::take(&mut data.get_temp_mut_or_default::<TemplateCache>(templates_key()).wanted))
}

pub fn set_templates(ctx: &egui::Context, templates: Option<Templates>) {
    ctx.data_mut(|data| {
        let cache = data.get_temp_mut_or_default::<TemplateCache>(templates_key());
        cache.ready = Some((std::sync::Arc::new(templates), std::time::Instant::now()));
        cache.pending = false;
    });
}

/// Right click on a tab. `several`: the strip has more than this tab.
pub struct TabMenuState {
    pub several: bool,
    pub pinned: bool,
    pub has_others_closable: bool,
    pub has_right_closable: bool,
    pub can_reopen: bool,
}

pub fn tab_menu(ui: &mut Ui, palette: &Palette, state: TabMenuState) -> Option<MenuAction> {
    let mut picked = None;
    begin(ui, palette);
    let p = &mut picked;
    item(ui, palette, Some(Icon::Plus), tr!("New tab", "Nova aba"), "Ctrl T", true, MenuAction::NewTab, p);
    item(ui, palette, Some(Icon::Copy), tr!("Duplicate tab", "Duplicar aba"), "", true, MenuAction::DuplicateTab, p);
    item(ui, palette, Some(Icon::Restore), tr!("Reopen closed tab", "Reabrir aba fechada"), "Ctrl Shift T", state.can_reopen, MenuAction::ReopenClosedTab, p);
    divider(ui, palette);
    item(
        ui,
        palette,
        Some(Icon::Star),
        if state.pinned { tr!("Unpin tab", "Desafixar aba") } else { tr!("Pin tab", "Fixar aba") },
        "",
        true,
        MenuAction::TogglePinTab,
        p,
    );
    item(ui, palette, Some(Icon::Desktop), tr!("New window", "Nova janela"), "Ctrl N", true, MenuAction::NewWindow, p);
    item(ui, palette, Some(Icon::Open), tr!("Move tab to new window", "Mover aba para nova janela"), "", state.several, MenuAction::MoveTabToWindow, p);
    divider(ui, palette);
    item(ui, palette, Some(Icon::Close), tr!("Close other tabs", "Fechar outras abas"), "", state.has_others_closable, MenuAction::CloseOtherTabs, p);
    item(ui, palette, Some(Icon::Close), tr!("Close tabs to the right", "Fechar abas à direita"), "", state.has_right_closable, MenuAction::CloseTabsRight, p);
    item(ui, palette, Some(Icon::Close), tr!("Close tab", "Fechar aba"), "Ctrl W", state.several && !state.pinned, MenuAction::CloseTab, p);
    picked
}

/// The toolbar's ⋯ menu.
pub fn more_menu(ui: &mut Ui, palette: &Palette, cx: MenuContext, has_selection: bool) -> Option<MenuAction> {
    let mut picked = None;
    begin(ui, palette);

    let p = &mut picked;
    item(ui, palette, Some(Icon::FolderPlus), tr!("New folder", "Nova pasta"), "Ctrl Shift N", true, MenuAction::NewFolder, p);
    item(ui, palette, Some(Icon::Plus), tr!("New tab", "Nova aba"), "Ctrl T", true, MenuAction::NewTab, p);
    divider(ui, palette);
    item(ui, palette, Some(Icon::Pen), tr!("Rename", "Renomear"), "F2", has_selection, MenuAction::Rename, p);
    item(ui, palette, Some(Icon::Trash), tr!("Move to Trash", "Mover para a Lixeira"), "Del", has_selection, MenuAction::MoveToTrash, p);
    item(ui, palette, Some(Icon::Copy), tr!("Copy path", "Copiar caminho"), "", true, MenuAction::CopyPath, p);
    item(ui, palette, Some(Icon::Terminal), tr!("Open in terminal", "Abrir no terminal"), "", true, MenuAction::OpenInTerminal, p);
    item(ui, palette, Some(Icon::Info), tr!("Info", "Informações"), "Ctrl I", true, MenuAction::Info, p);
    divider(ui, palette);
    item(ui, palette, Some(Icon::Forward), tr!("Connect to server…", "Conectar a servidor…"), "Ctrl K", true, MenuAction::ConnectServer, p);
    item(ui, palette, Some(Icon::Forward), tr!("Go to folder…", "Ir para pasta…"), "Ctrl L", true, MenuAction::GoToPath, p);
    let hidden = cx.show_hidden.then_some(Icon::Check);
    item(ui, palette, hidden, tr!("Show hidden files", "Mostrar ocultos"), "Ctrl H", true, MenuAction::ToggleHidden, p);
    item(ui, palette, cx.split.then_some(Icon::Check), tr!("Two panes", "Dois painéis"), "F3", true, MenuAction::ToggleSplit, p);
    item(ui, palette, Some(Icon::Columns), tr!("Compare panes", "Comparar painéis"), "", cx.split, MenuAction::ComparePanes, p);
    item(ui, palette, Some(Icon::Restore), tr!("Undo", "Desfazer"), "Ctrl Z", cx.can_undo, MenuAction::Undo, p);
    item(ui, palette, Some(Icon::Redo), tr!("Redo", "Refazer"), "Ctrl Shift Z", cx.can_redo, MenuAction::Redo, p);
    divider(ui, palette);
    item(ui, palette, Some(Icon::Gear), tr!("Settings", "Configurações"), "Ctrl ,", true, MenuAction::Settings, p);

    picked
}

/// The toolbar's sort button menu: the same rows as "Sort by".
pub fn sort_menu(ui: &mut Ui, palette: &Palette, now: (SortKey, SortOrder, Option<GroupBy>)) -> Option<MenuAction> {
    let mut picked = None;
    begin(ui, palette);
    sort_items(ui, palette, now, &mut picked);
    picked
}

fn sort_items(
    ui: &mut Ui,
    palette: &Palette,
    (sort, order, group): (SortKey, SortOrder, Option<GroupBy>),
    p: &mut Option<MenuAction>,
) {
    for key in [SortKey::Name, SortKey::Size, SortKey::Modified, SortKey::Created, SortKey::Kind] {
        item(ui, palette, (sort == key).then_some(Icon::Check), key.label(), "", true, MenuAction::SortBy(key), p);
    }
    divider(ui, palette);
    for o in [SortOrder::Ascending, SortOrder::Descending] {
        item(ui, palette, (order == o).then_some(Icon::Check), o.label(), "", true, MenuAction::SetSortOrder(o), p);
    }
    let Some(group) = group else { return };
    divider(ui, palette);
    section_label(ui, palette, tr!("Group by", "Agrupar por"));
    for (by, label) in [
        (GroupBy::None, tr!("None", "Nenhum")),
        (GroupBy::Kind, tr!("Kind", "Tipo")),
        (GroupBy::Date, tr!("Date", "Data")),
    ] {
        item(ui, palette, (group == by).then_some(Icon::Check), label, "", true, MenuAction::GroupBy(by), p);
    }
}

pub(crate) fn begin(ui: &mut Ui, palette: &Palette) {
    // An explicit width, not the available one: the popup would otherwise span
    // the rest of the window.
    ui.set_width(palette.m.menu_w);
    ui.spacing_mut().item_spacing = Vec2::ZERO;
}

/// Allocates one menu row and paints its hover plate, icon and label.
pub(crate) fn row(ui: &mut Ui, palette: &Palette, icon: Option<Icon>, label: &str, enabled: bool) -> (Response, Rect) {
    row_right(ui, palette, icon, label, enabled, 0.0)
}

pub(crate) fn row_right(ui: &mut Ui, palette: &Palette, icon: Option<Icon>, label: &str, enabled: bool, right_reserve: f32) -> (Response, Rect) {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), palette.m.menu_item_h), sense);
    let painter = ui.painter();
    if enabled && (response.hovered() || response.has_focus()) {
        painter.rect_filled(rect, CornerRadius::same(6), palette.raised);
    }
    let color = if enabled { palette.text } else { palette.text_disabled };
    if let Some(icon) = icon {
        let icon_color = if enabled { palette.text_tertiary } else { palette.text_disabled };
        paint(painter, Rect::from_center_size(pos2(rect.left() + 17.0, rect.center().y), Vec2::splat(15.0)), icon, icon_color);
    }
    let text_right = (rect.right() - 10.0 - right_reserve).max(rect.left() + 35.0);
    let text_rect = Rect::from_min_max(pos2(rect.left() + 34.0, rect.top()), pos2(text_right, rect.bottom()));
    deco::label_in(ui, text_rect, label, palette.text_font(13.0), color);
    (response, rect)
}

/// One menu row with an optional shortcut on the right.
#[allow(clippy::too_many_arguments)]
pub(crate) fn item(
    ui: &mut Ui,
    palette: &Palette,
    icon: Option<Icon>,
    label: &str,
    shortcut: &str,
    enabled: bool,
    action: MenuAction,
    picked: &mut Option<MenuAction>,
) {
    let reserve = if shortcut.is_empty() {
        0.0
    } else {
        deco::line(ui, shortcut, palette.text_font(11.5), palette.text_tertiary, f32::INFINITY).size().x + 12.0
    };
    let (response, rect) = row_right(ui, palette, icon, label, enabled, reserve);
    if !shortcut.is_empty() {
        let color = if enabled { palette.text_tertiary } else { palette.text_disabled };
        deco::label_right(ui, rect.shrink2(vec2(10.0, 0.0)), shortcut, palette.text_font(11.5), color);
    }
    if enabled && response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if enabled && response.clicked() {
        *picked = Some(action);
        ui.close();
    }
}

/// One app's row, its icon where the glyphs sit; true when clicked.
pub(crate) fn app_item(ui: &mut Ui, palette: &Palette, app: &qk_core::apps::DesktopApp, note: &str) -> bool {
    let reserve = if note.is_empty() {
        0.0
    } else {
        deco::line(ui, note, palette.text_font(11.5), palette.text_tertiary, f32::INFINITY).size().x + 12.0
    };
    let (response, rect) = row_right(ui, palette, None, &app.name, true, reserve);
    if let Some(icon) = crate::app_picker::app_icon(ui.ctx(), &app.id) {
        let at = Rect::from_center_size(pos2(rect.left() + 17.0, rect.center().y), Vec2::splat(16.0));
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        ui.painter().image(icon.id(), at, uv, egui::Color32::WHITE);
    }
    if !note.is_empty() {
        deco::label_right(ui, rect.shrink2(vec2(10.0, 0.0)), note, palette.text_font(11.5), palette.text_tertiary);
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if response.clicked() {
        ui.close();
    }
    response.clicked()
}

/// A row that opens a submenu on hover; the caller shows the submenu.
fn submenu_item(ui: &mut Ui, palette: &Palette, icon: Icon, label: &str) -> Response {
    let (response, rect) = row_right(ui, palette, Some(icon), label, true, 18.0);
    paint(
        ui.painter(),
        Rect::from_center_size(pos2(rect.right() - 16.0, rect.center().y), Vec2::splat(12.0)),
        Icon::ChevronRight,
        palette.text_tertiary,
    );
    response
}

/// A small heading over a group of rows ("Templates").
fn section_label(ui: &mut Ui, palette: &Palette, text: &str) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
    let label = Rect::from_min_max(pos2(rect.left() + 10.0, rect.top() + 4.0), pos2(rect.right() - 10.0, rect.bottom()));
    deco::label_in(ui, label, text, palette.label_font(), palette.text_tertiary);
}

pub(crate) fn divider(ui: &mut Ui, palette: &Palette) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 11.0), Sense::hover());
    let y = rect.center().y;
    deco::rule(ui.painter(), pos2(rect.left() + 5.0, y), pos2(rect.right() - 5.0, y), palette.separator, palette);
}
