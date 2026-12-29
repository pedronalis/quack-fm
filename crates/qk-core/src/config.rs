//! User configuration at `$XDG_CONFIG_HOME/quack/config.toml`.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::group::GroupBy;
use crate::places::{config_file, home};
use crate::sort::{SortKey, SortOrder};
use crate::favorites::Favorite;
use crate::lang::Language;
use crate::tags::TagDef;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ShortcutPreset {
    /// Ctrl-based shortcuts, the Linux convention.
    #[default]
    Linux,
    /// ⌘-based shortcuts (Super stands in for Cmd).
    Mac,
}

/// Light, dark, or whatever the desktop says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ThemeChoice {
    #[default]
    Dark,
    Light,
    System,
}

/// How tall rows are.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Density {
    Compact,
    #[default]
    Standard,
    Comfortable,
}

impl Density {
    /// Row heights are multiplied by this.
    pub fn factor(self) -> f32 {
        match self {
            Self::Compact => 0.85,
            Self::Standard => 1.0,
            Self::Comfortable => 1.15,
        }
    }
}

/// Where the columns view starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum FirstColumn {
    /// At the sidebar place that holds the open folder.
    #[default]
    Place,
    /// With as many folders above the open one as the screen has room for.
    FillAbove,
}

/// A column of the list view besides the name, which is always there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ListColumn {
    /// When the item arrived in its folder: the inode's change time, the
    /// nearest Linux has to the Finder's "Date Added".
    Added,
    Size,
    Kind,
    Modified,
    Created,
    Accessed,
    Tags,
    Duration,
    Dimensions,
}

impl ListColumn {
    pub const ALL: [ListColumn; 9] = [
        Self::Added,
        Self::Size,
        Self::Kind,
        Self::Modified,
        Self::Created,
        Self::Accessed,
        Self::Tags,
        Self::Duration,
        Self::Dimensions,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Added => tr!("Date added", "Adicionado em"),
            Self::Size => tr!("Size", "Tamanho"),
            Self::Kind => tr!("Type", "Tipo"),
            Self::Modified => tr!("Modified", "Modificado"),
            Self::Created => tr!("Created", "Criado"),
            Self::Accessed => tr!("Last accessed", "Último acesso"),
            Self::Tags => "Tags",
            Self::Duration => tr!("Duration", "Duração"),
            Self::Dimensions => tr!("Dimensions", "Dimensões"),
        }
    }
}

/// What the size of a folder reads as.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum FolderSize {
    /// "48 items".
    #[default]
    Items,
    /// The bytes of everything inside.
    Bytes,
}

/// "Today, 09:15" or "2026-10-20 09:15".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum DateStyle {
    #[default]
    Relative,
    Full,
}

/// The view a new tab opens in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ViewKind {
    #[default]
    Columns,
    List,
    Icons,
    Gallery,
}

/// What one folder was left showing. A part never chosen there is taken
/// from the nearest folder above that chose it, or from the defaults.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderView {
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<ViewKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<SortKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<SortOrder>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<GroupBy>,
}

/// Folders remembered at most; the oldest choice goes first.
pub const MAX_FOLDER_VIEWS: usize = 500;

/// Leaves out paths TOML cannot name (not UTF-8): they would fail the whole save.
fn utf8_paths<S: serde::Serializer>(paths: &[PathBuf], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(paths.iter().filter(|p| p.to_str().is_some()))
}

/// Leaves out the folders TOML cannot name (not UTF-8): they would fail the
/// whole save. Their choice lasts until Quack closes.
fn utf8_folder_views<S: serde::Serializer>(views: &[FolderView], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(views.iter().filter(|v| v.path.to_str().is_some()))
}

/// Skips an entry this build cannot read rather than losing the whole file.
fn lenient_folder_views<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<FolderView>, D::Error> {
    let Some(toml::Value::Array(values)) = Option::<toml::Value>::deserialize(deserializer)? else { return Ok(Vec::new()) };
    Ok(values.into_iter().filter_map(|value| value.try_into().ok()).collect())
}

/// How large each view draws its items, in percent of standard.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ItemSizes {
    pub list: u16,
    pub columns: u16,
    pub icons: u16,
    pub gallery: u16,
}

impl Default for ItemSizes {
    fn default() -> Self {
        Self { list: 100, columns: 100, icons: 100, gallery: 100 }
    }
}

impl ItemSizes {
    pub fn get(&self, view: ViewKind) -> u16 {
        match view {
            ViewKind::List => self.list,
            ViewKind::Columns => self.columns,
            ViewKind::Icons => self.icons,
            ViewKind::Gallery => self.gallery,
        }
    }

    /// `view`'s size `steps` tens of percent larger (or smaller), within
    /// `ITEM_SIZES`; `None` back to standard.
    pub fn step(&mut self, view: ViewKind, steps: Option<i32>) {
        let size = match view {
            ViewKind::List => &mut self.list,
            ViewKind::Columns => &mut self.columns,
            ViewKind::Icons => &mut self.icons,
            ViewKind::Gallery => &mut self.gallery,
        };
        *size = match steps {
            Some(steps) => snap_item_size(i32::from(*size) + steps * ITEM_SIZE_STEP),
            None => 100,
        };
    }

    fn clamped(self) -> Self {
        let snap = |s: u16| snap_item_size(i32::from(s));
        Self { list: snap(self.list), columns: snap(self.columns), icons: snap(self.icons), gallery: snap(self.gallery) }
    }
}

/// On the steps of `ITEM_SIZE_STEP`, within `ITEM_SIZES`.
fn snap_item_size(size: i32) -> u16 {
    let step = ITEM_SIZE_STEP;
    let snapped = (size + step / 2).div_euclid(step) * step;
    snapped.clamp(i32::from(*ITEM_SIZES.start()), i32::from(*ITEM_SIZES.end())) as u16
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// The file could not be read or copied when Quack opened: never written over.
    #[serde(skip)]
    pub read_only: bool,
    pub language: Language,
    pub show_hidden: bool,
    /// Kept in step with `theme` for older readers; `theme` decides.
    pub dark: bool,
    pub theme: ThemeChoice,
    /// Text size in percent, 90 to 150.
    pub text_scale: u16,
    pub density: Density,
    /// The whole interface in percent: 100, 125, 150 or 200.
    pub ui_scale: u16,
    pub high_contrast: bool,
    pub reduce_motion: bool,
    /// Outline the item the keyboard is on, always.
    pub focus_ring: bool,
    /// Ask GitHub once a day for a newer version. Off, nothing goes online.
    pub release_notice: bool,
    pub first_column: FirstColumn,
    /// Most columns side by side, 2 to 4.
    pub columns_on_screen: u8,
    /// Least width of a column, in points.
    pub column_min_w: u16,
    /// The columns view shows the preview as its last column instead of the pane.
    pub preview_column: bool,
    /// The list's columns after the name, in order.
    pub list_columns: Vec<ListColumn>,
    /// List columns dragged to a width of their own, in points at standard
    /// text size; the others keep theirs.
    pub list_widths: std::collections::BTreeMap<ListColumn, u16>,
    /// The sidebar and the pane dragged to a width; `None` follows the window.
    pub sidebar_w: Option<u16>,
    pub pane_w: Option<u16>,
    /// The pane stays open with nothing selected, describing the folder.
    pub pane_pinned: bool,
    /// The pane's picture dragged to a height of its own, in points.
    pub pane_art_h: Option<u16>,
    /// Ctrl+wheel and Ctrl+= / − / 0: each view's item size.
    pub item_size: ItemSizes,
    pub folder_size: FolderSize,
    pub dates: DateStyle,
    pub default_view: ViewKind,
    pub folders_first: bool,
    /// Verify copied/moved files against their source using BLAKE3.
    #[serde(default)]
    pub verify_copies: bool,
    /// Show monochrome Git status badges (`M`, `A`, `?`, `!`) when enabled.
    #[serde(default)]
    pub git_badges: bool,
    /// H, J, K and L move like the arrows.
    pub vim_keys: bool,
    /// Custom keyboard shortcuts (`action_id -> chord`), empty means defaults.
    #[serde(default)]
    pub keybindings: std::collections::BTreeMap<String, String>,
    /// Index files and folders whose name starts with a dot.
    pub index_hidden: bool,
    pub shortcut_preset: ShortcutPreset,
    pub sort: SortKey,
    pub sort_order: SortOrder,
    /// Roots covered by the global index (used from M3 onwards).
    #[serde(serialize_with = "utf8_paths")]
    pub index_roots: Vec<PathBuf>,
    /// Extra folder names, relative suffixes or paths excluded from the index and searches.
    #[serde(default)]
    pub index_exclude: Vec<String>,
    /// Directories restored on startup (used from M1 onwards).
    #[serde(serialize_with = "utf8_paths")]
    pub last_dirs: Vec<PathBuf>,
    /// The ten most recently connected servers, never credentials.
    pub servers: Vec<String>,
    /// The view and sort each folder was left in, oldest first. A folder
    /// without one takes its nearest ancestor's. `[[folder_views]]` tables.
    #[serde(deserialize_with = "lenient_folder_views", serialize_with = "utf8_folder_views")]
    pub folder_views: Vec<FolderView>,
    /// The sidebar's favorites once edited; `None` shows Home and the XDG
    /// folders. Near the end: TOML writes it as `[[favorites]]` tables.
    #[serde(deserialize_with = "crate::favorites::lenient")]
    pub favorites: Option<Vec<Favorite>>,
    /// The tags, in the order they are shown. Last: TOML writes it as
    /// `[[tags]]` tables, which must follow every plain key.
    #[serde(deserialize_with = "crate::tags::lenient_list")]
    pub tags: Vec<TagDef>,
    /// Custom actions, in menu order. `[[actions]]` tables, after the plain keys.
    #[serde(deserialize_with = "crate::exec::lenient_list")]
    pub actions: Vec<crate::exec::UserAction>,
    /// User-saved searches. `[[saved_searches]]` tables.
    #[serde(default)]
    pub saved_searches: Vec<SavedSearch>,
}

/// A named search pinned in the search results filter bar.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedSearch {
    pub name: String,
    pub query: String,
    #[serde(default)]
    pub content: bool,
}

pub const TEXT_SCALES: std::ops::RangeInclusive<u16> = 90..=150;
pub const UI_SCALES: [u16; 5] = [100, 125, 133, 150, 200];
pub const COLUMNS_ON_SCREEN: std::ops::RangeInclusive<u8> = 2..=4;
pub const COLUMN_WIDTHS: std::ops::RangeInclusive<u16> = 160..=360;
pub const SIDEBAR_WIDTHS: std::ops::RangeInclusive<u16> = 160..=420;
pub const PANE_WIDTHS: std::ops::RangeInclusive<u16> = 240..=720;
pub const DEFAULT_COLUMN_MIN_W: u16 = 220;
pub const PANE_ART_HEIGHTS: std::ops::RangeInclusive<u16> = 120..=640;
pub const LIST_WIDTHS: std::ops::RangeInclusive<u16> = 48..=480;
pub const ITEM_SIZES: std::ops::RangeInclusive<u16> = 70..=200;
pub const ITEM_SIZE_STEP: i32 = 10;

impl Default for Config {
    fn default() -> Self {
        Self::default_with_roots(default_index_roots())
    }
}

impl Config {
    fn default_with_roots(index_roots: Vec<PathBuf>) -> Self {
        Self {
            read_only: false,
            language: Language::Auto,
            show_hidden: false,
            dark: true,
            theme: ThemeChoice::Dark,
            text_scale: 100,
            density: Density::Standard,
            ui_scale: 100,
            high_contrast: false,
            reduce_motion: false,
            focus_ring: false,
            release_notice: false,
            first_column: FirstColumn::Place,
            columns_on_screen: 3,
            column_min_w: DEFAULT_COLUMN_MIN_W,
            preview_column: false,
            list_columns: vec![ListColumn::Size, ListColumn::Kind, ListColumn::Modified],
            list_widths: Default::default(),
            sidebar_w: None,
            pane_w: None,
            pane_pinned: false,
            pane_art_h: None,
            item_size: ItemSizes::default(),
            folder_size: FolderSize::Items,
            dates: DateStyle::Relative,
            default_view: ViewKind::Columns,
            folders_first: true,
            verify_copies: false,
            git_badges: false,
            vim_keys: false,
            keybindings: std::collections::BTreeMap::new(),
            index_hidden: false,
            shortcut_preset: ShortcutPreset::default(),
            sort: SortKey::default(),
            sort_order: SortOrder::default(),
            index_roots,
            index_exclude: Vec::new(),
            last_dirs: vec![home()],
            servers: Vec::new(),
            folder_views: Vec::new(),
            favorites: None,
            tags: crate::tags::default_tags(),
            actions: Vec::new(),
            saved_searches: Vec::new(),
        }
    }
}

fn default_index_roots() -> Vec<PathBuf> {
    let mut roots = vec![home()];
    let user = std::env::var("USER").unwrap_or_default();
    if !user.is_empty() {
        let removable = PathBuf::from(format!("/run/media/{user}"));
        if removable.is_dir() {
            roots.push(removable);
        }
    }
    if PathBuf::from("/mnt").is_dir() {
        roots.push(PathBuf::from("/mnt"));
    }
    roots
}

/// What the mistakes in a config file cost, for the notice at startup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigMistakes {
    /// The settings that took their default or lost an entry.
    pub settings: Vec<String>,
    /// The file as it was, kept beside it; `None` when it could not be.
    pub copy: Option<PathBuf>,
}

impl ConfigMistakes {
    pub fn notice(&self) -> String {
        let Some(copy) = self.copy.as_ref().and_then(|copy| copy.file_name()) else {
            return tr!("The settings file cannot be read or copied. No change will be saved", "Não deu para ler nem copiar o arquivo de configurações. Nada será salvo").into();
        };
        let copy = copy.to_string_lossy();
        if self.settings.is_empty() {
            return trf!("The settings file has mistakes. The original is kept as {}", "O arquivo de configurações tem erros. O original ficou em {}", copy);
        }
        trf!("Settings with mistakes: {}. The original is kept as {}", "Configurações com erro: {}. O original ficou em {}", self.settings.join(", "), copy)
    }
}

/// The settings in `path` that can be read. When some cannot, the file as it
/// was is copied beside it: the next save writes over it.
fn load_from(path: &std::path::Path) -> (Config, Option<ConfigMistakes>) {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return (Config::default(), None),
        Err(_) => return (Config { read_only: true, ..Config::default() }, Some(ConfigMistakes { settings: Vec::new(), copy: None })),
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut table = toml::Table::new();
    let mut settings: Vec<String> = Vec::new();
    for (key, value) in toml::de::DeTable::parse_recoverable(&text).0.into_inner() {
        let key = key.into_inner().into_owned();
        let mut lost = false;
        if let Some(value) = readable(value, &mut lost) {
            table.insert(key.clone(), value);
        }
        if lost {
            settings.push(key);
        }
    }
    let whole = std::str::from_utf8(&bytes).ok().and_then(parse);
    let broken = whole.is_none();
    let mut config = whole.unwrap_or_else(|| {
        // Each setting read alone: a mistake in one never costs the others.
        table.retain(|key, value| {
            let reads = toml::Table::from_iter([(key.to_string(), value.clone())]).try_into::<Config>().is_ok();
            if !reads {
                settings.push(key.to_string());
            }
            reads
        });
        toml::to_string(&table).ok().and_then(|text| parse(&text)).unwrap_or_default()
    });
    // These leave a broken entry out and read on.
    let lists = [
        ("actions", config.actions.len()),
        ("favorites", config.favorites.as_ref().map_or(0, Vec::len)),
        ("folder_views", config.folder_views.len()),
        ("servers", config.servers.len()),
        ("tags", config.tags.len()),
    ];
    let short = |key: &str, kept: usize| table.get(key).is_some_and(|value| value.as_array().is_none_or(|all| all.len() > kept));
    settings.extend(lists.iter().filter(|(key, kept)| short(key, *kept)).map(|(key, _)| key.to_string()));
    settings.sort();
    settings.dedup();
    let mistakes = (broken || !settings.is_empty()).then(|| ConfigMistakes { settings, copy: keep_copy(path, &bytes).ok() });
    config.read_only = mistakes.as_ref().is_some_and(|mistakes| mistakes.copy.is_none());
    (config, mistakes)
}

/// `value` without the parts that no type can hold, such as a date that does
/// not exist or a number too big; `lost` tells there was one.
fn readable(value: toml::Spanned<toml::de::DeValue<'_>>, lost: &mut bool) -> Option<toml::Value> {
    use toml::de::DeValue;
    match value.into_inner() {
        DeValue::Array(all) => Some(all.into_iter().filter_map(|value| readable(value, lost)).collect::<Vec<_>>().into()),
        DeValue::Table(table) => {
            let kept = table.into_iter().filter_map(|(key, value)| Some((key.into_inner().into_owned(), readable(value, lost)?)));
            Some(toml::Value::Table(kept.collect()))
        }
        plain => {
            let value = toml::Value::deserialize(toml::de::ValueDeserializer::from(toml::Spanned::new(0..0, plain))).ok();
            *lost |= value.is_none();
            value
        }
    }
}

/// Copies the config beside it under a free name; the same content is never
/// kept twice, and no older copy is written over.
fn keep_copy(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<PathBuf> {
    let mut n = 1;
    loop {
        let copy = path.with_file_name(if n == 1 { "config.broken.toml".into() } else { format!("config.broken-{n}.toml") });
        match std::fs::read(&copy) {
            Ok(kept) if kept == bytes => return Ok(copy),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                std::fs::copy(path, &copy).and_then(|_| std::fs::File::open(&copy)?.sync_all()).inspect_err(|_| {
                    let _ = std::fs::remove_file(&copy);
                })?;
                return Ok(copy);
            }
            Err(err) => return Err(err),
            Ok(_) => n += 1,
        }
    }
}

fn parse(text: &str) -> Option<Config> {
    let mut config = toml::from_str::<Config>(text).ok()?;
    // Written before there was a theme choice: the old switch decides.
    let has_theme = text.lines().any(|line| {
        line.trim_start()
            .strip_prefix("theme")
            .is_some_and(|rest| rest.trim_start().starts_with('='))
    });
    if !has_theme {
        config.theme = if config.dark { ThemeChoice::Dark } else { ThemeChoice::Light };
    }
    // Written when shortcuts went by their Portuguese names.
    for (id, portuguese, _) in crate::keybindings::SHORTCUTS {
        if let Some(chord) = config.keybindings.remove(portuguese) {
            config.keybindings.entry(id.into()).or_insert(chord);
        }
    }
    Some(config.clamped())
}

fn save_to(path: &std::path::Path, config: &Config) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text = toml::to_string_pretty(config)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err.to_string()))?;
    // What cannot be read in there was typed by hand: kept, or not written over.
    if config.read_only || matches!(load_from(path), (_, Some(ConfigMistakes { copy: None, .. }))) {
        return Err(std::io::Error::other("the file could not be read, or has mistakes and could not be copied"));
    }
    // Written beside it and renamed over it: a crash mid-write never leaves
    // half a file, and a reader sees the old one or the new one. A linked
    // config (dotfiles) is written where the link points, with its mode.
    let path = &std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mode = std::fs::metadata(path).map(|m| m.permissions()).ok();
    let mut temp = path.as_os_str().to_os_string();
    temp.push(format!(".{}.tmp", std::process::id()));
    let temp = std::path::PathBuf::from(temp);
    {
        use std::io::Write;
        let mut file = std::fs::File::create(&temp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
    }
    if let Some(mode) = mode {
        let _ = std::fs::set_permissions(&temp, mode);
    }
    std::fs::rename(&temp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&temp);
    })?;
    if let Some(parent) = path.parent() {
        crate::fsutil::sync_dir(parent);
    }
    Ok(())
}

/// Tags a hand-edited file may have broken: no id twice, no bit twice or out
/// of range (moved to a free one), names and colours cleaned, at most 63.
fn clamped_tags(tags: Vec<TagDef>) -> Vec<TagDef> {
    let mut kept: Vec<(TagDef, bool)> = Vec::new();
    for mut tag in tags {
        let id = tag.id.trim().to_string();
        if id.is_empty() || id.contains(',') || kept.iter().any(|(t, _)| t.id == id) {
            continue;
        }
        let Some(name) = crate::tags::clean_name(&tag.name) else { continue };
        tag.id = id;
        tag.name = name;
        tag.color = crate::tags::clean_hex(&tag.color).unwrap_or_else(|| crate::tags::FALLBACK_COLOR.to_string());
        let clash = usize::from(tag.bit) >= crate::tags::MAX_TAGS || kept.iter().any(|(t, ok)| *ok && t.bit == tag.bit);
        kept.push((tag, !clash));
    }
    // A moved tag keeps its place in the order; only its bit changes.
    let mut taken: Vec<TagDef> = kept.iter().filter(|(_, ok)| *ok).map(|(t, _)| t.clone()).collect();
    let mut out = Vec::new();
    for (mut tag, ok) in kept {
        if !ok {
            let Some(bit) = crate::tags::free_bit(&taken) else { continue };
            tag.bit = bit;
            taken.push(tag.clone());
        }
        out.push(tag);
    }
    out
}

impl Config {
    /// Values a hand-edited file may have put out of range, brought back in.
    pub fn clamped(mut self) -> Self {
        self.servers = self.servers.into_iter().filter_map(|s| crate::network::server_uri(&s).ok()).fold(Vec::new(), |mut kept, uri| { if kept.len() < 10 && !kept.contains(&uri) { kept.push(uri); } kept });
        self.text_scale = self.text_scale.clamp(*TEXT_SCALES.start(), *TEXT_SCALES.end());
        if !UI_SCALES.contains(&self.ui_scale) {
            self.ui_scale = 100;
        }
        self.columns_on_screen =
            self.columns_on_screen.clamp(*COLUMNS_ON_SCREEN.start(), *COLUMNS_ON_SCREEN.end());
        self.column_min_w = self.column_min_w.clamp(*COLUMN_WIDTHS.start(), *COLUMN_WIDTHS.end());
        let within = |range: &std::ops::RangeInclusive<u16>, w: u16| w.clamp(*range.start(), *range.end());
        self.sidebar_w = self.sidebar_w.map(|w| within(&SIDEBAR_WIDTHS, w));
        self.pane_w = self.pane_w.map(|w| within(&PANE_WIDTHS, w));
        self.pane_art_h = self.pane_art_h.map(|h| within(&PANE_ART_HEIGHTS, h));
        self.favorites = self.favorites.take().map(crate::favorites::clamped);
        for w in self.list_widths.values_mut() {
            *w = within(&LIST_WIDTHS, *w);
        }
        self.item_size = self.item_size.clamped();
        let mut seen = Vec::new();
        self.list_columns.retain(|column| {
            let fresh = !seen.contains(column);
            seen.push(*column);
            fresh
        });
        self.tags = clamped_tags(std::mem::take(&mut self.tags));
        let mut seen_excludes = Vec::new();
        for rule in std::mem::take(&mut self.index_exclude) {
            let trimmed = rule.trim().trim_end_matches('/').to_string();
            if !trimmed.is_empty() && !seen_excludes.contains(&trimmed) {
                seen_excludes.push(trimmed);
            }
        }
        self.index_exclude = seen_excludes;
        self
    }

    /// Every look and behaviour back to its default; the folders the index
    /// covers and the ones restored on startup stay.
    pub fn reset_preferences(&self) -> Self {
        Self {
            read_only: self.read_only,
            index_exclude: self.index_exclude.clone(),
            last_dirs: self.last_dirs.clone(),
            servers: self.servers.clone(),
            favorites: self.favorites.clone(),
            tags: self.tags.clone(),
            actions: self.actions.clone(),
            saved_searches: self.saved_searches.clone(),
            ..Self::default_with_roots(self.index_roots.clone())
        }
    }

    /// The view and the sort `dir` was left in, each from `dir` or else its
    /// nearest ancestor that chose one; `None` takes the default.
    pub fn folder_view(&self, dir: &std::path::Path) -> (Option<ViewKind>, Option<(SortKey, SortOrder)>) {
        let chosen = |dir: &std::path::Path| self.folder_views.iter().find(|v| v.path == dir);
        let view = dir.ancestors().find_map(|dir| chosen(dir)?.view);
        let sort = dir.ancestors().find_map(|dir| chosen(dir).and_then(|v| Some((v.sort?, v.order.unwrap_or_default()))));
        (view, sort)
    }

    /// How `dir` was left gathered, itself or its nearest ancestor that chose.
    pub fn folder_group(&self, dir: &std::path::Path) -> GroupBy {
        let chosen = |dir: &std::path::Path| self.folder_views.iter().find(|v| v.path == dir)?.group;
        dir.ancestors().find_map(chosen).unwrap_or_default()
    }

    pub fn remember_folder_group(&mut self, dir: &std::path::Path, group: GroupBy) {
        self.choose_for(dir, |entry| entry.group = Some(group));
    }

    /// Remembers what changed in `dir` (the parts given), as the newest choice.
    pub fn remember_folder_view(&mut self, dir: &std::path::Path, view: Option<ViewKind>, sort: Option<(SortKey, SortOrder)>) {
        self.choose_for(dir, |entry| {
            entry.view = view.or(entry.view);
            if let Some((key, order)) = sort {
                (entry.sort, entry.order) = (Some(key), Some(order));
            }
        });
    }

    fn choose_for(&mut self, dir: &std::path::Path, change: impl FnOnce(&mut FolderView)) {
        let at = self.folder_views.iter().position(|v| v.path == dir);
        let new = || FolderView { path: dir.to_path_buf(), view: None, sort: None, order: None, group: None };
        let mut entry = at.map_or_else(new, |i| self.folder_views.remove(i));
        change(&mut entry);
        self.folder_views.push(entry);
        let excess = self.folder_views.len().saturating_sub(MAX_FOLDER_VIEWS);
        self.folder_views.drain(..excess);
    }

    /// Whether the window is dark, given what the desktop prefers when the
    /// choice is "System" (`None` when it does not say).
    pub fn is_dark(&self, system_dark: Option<bool>) -> bool {
        match self.theme {
            ThemeChoice::Dark => true,
            ThemeChoice::Light => false,
            ThemeChoice::System => system_dark.unwrap_or(true),
        }
    }

    /// The list shows lengths or picture sizes, which the listing must read.
    pub fn list_media(&self) -> bool {
        self.list_columns.iter().any(|c| matches!(c, ListColumn::Duration | ListColumn::Dimensions))
    }

    /// The user's config, whose language is the interface's from here on, and
    /// what the mistakes in its file cost.
    pub fn load() -> (Self, Option<ConfigMistakes>) {
        // Named before the language is known.
        let tags = crate::tags::default_tags();
        let (mut config, mistakes) = load_from(&config_file());
        crate::lang::use_language(config.language);
        crate::tags::follow_language(&mut config.tags, &tags);
        (config, mistakes)
    }

    pub fn save(&self) -> std::io::Result<()> {
        save_to(&config_file(), self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn roundtrips_through_toml() {
        let path = std::env::temp_dir().join(format!("quack-config-{}.toml", std::process::id()));
        let _ = std::fs::remove_file(&path);

        let cfg = Config {
            show_hidden: true,
            shortcut_preset: ShortcutPreset::Mac,
            index_roots: vec![PathBuf::from("/tmp/a")],
            ..Config::default()
        };
        save_to(&path, &cfg).unwrap();

        let read = load_from(&path).0;
        assert!(read.show_hidden);
        assert_eq!(read.shortcut_preset, ShortcutPreset::Mac);
        assert_eq!(read.index_roots, vec![PathBuf::from("/tmp/a")]);

        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn tags_roundtrip_as_tables_after_every_plain_key() {
        let mut tags = crate::tags::default_tags();
        tags.push(TagDef { id: "tm1abc".into(), name: "Mangá".into(), color: "#4a7fb0".into(), bit: 40 });
        tags.swap(0, 7);
        let cfg = Config { tags: tags.clone(), ..Config::default() };
        let text = toml::to_string_pretty(&cfg).unwrap();
        let first_table = text.find("[[tags]]").unwrap();
        assert!(text[first_table..].lines().all(|l| !l.starts_with("last_dirs")), "{text}");
        assert_eq!(parse(&text).unwrap().tags, tags);
    }

    #[test]
    fn favorites_and_pane_roundtrip_and_old_files_keep_the_defaults() {
        let favorites = vec![
            Favorite { path: "/home/p/Vídeos".into(), name: "Videos".into(), icon: crate::PlaceIcon::Videos },
            Favorite { path: "/home/p/Vídeos/Anime/Frieren".into(), name: "Frieren".into(), icon: crate::PlaceIcon::Tv },
        ];
        let cfg = Config { favorites: Some(favorites.clone()), pane_pinned: true, pane_art_h: Some(300), ..Config::default() };
        let text = toml::to_string_pretty(&cfg).unwrap();
        assert!(text.contains("icon = \"tv\""), "{text}");
        let read = parse(&text).unwrap();
        assert_eq!(read.favorites, Some(favorites));
        assert!(read.pane_pinned);
        assert_eq!(read.pane_art_h, Some(300));

        let old = parse("show_hidden = true\n").unwrap();
        assert_eq!(old.favorites, None);
        assert!(!old.pane_pinned);
        assert_eq!(parse("pane_art_h = 9000\n").unwrap().pane_art_h, Some(*PANE_ART_HEIGHTS.end()));
        // Edited favorites are the user's, not a preference to reset.
        assert_eq!(read.reset_preferences().favorites, read.favorites);
    }

    #[test]
    fn folder_views_roundtrip_and_subfolders_take_the_nearest_choice() {
        let mut cfg = Config { favorites: Some(Vec::new()), ..Config::default() };
        cfg.remember_folder_view(Path::new("/f/Fotos"), Some(ViewKind::Gallery), None);
        cfg.remember_folder_view(Path::new("/f/Fotos"), None, Some((SortKey::Size, SortOrder::Descending)));
        // Only the view chosen below: the sort still comes from above.
        cfg.remember_folder_view(Path::new("/f/Fotos/2024/raw"), Some(ViewKind::List), None);
        cfg.remember_folder_view(Path::new("/f/Docs"), None, Some((SortKey::Modified, SortOrder::Ascending)));
        let text = toml::to_string_pretty(&cfg).unwrap();
        let read = parse(&text).unwrap();
        assert_eq!(read.folder_views, cfg.folder_views, "{text}");
        assert_eq!(read.favorites, Some(Vec::new()));
        let size = Some((SortKey::Size, SortOrder::Descending));
        let view_of = |dir: &str| read.folder_view(Path::new(dir));
        assert_eq!(view_of("/f/Fotos"), (Some(ViewKind::Gallery), size));
        assert_eq!(view_of("/f/Fotos/2024"), (Some(ViewKind::Gallery), size));
        assert_eq!(view_of("/f/Fotos/2024/raw/a"), (Some(ViewKind::List), size));
        assert_eq!(view_of("/f/Docs/x"), (None, Some((SortKey::Modified, SortOrder::Ascending))));
        assert_eq!(view_of("/f"), (None, None));
        assert_eq!(view_of("/f/Fotoss"), (None, None));
        // An old file has none; resetting the preferences forgets them.
        assert!(parse("show_hidden = true\n").unwrap().folder_views.is_empty());
        assert!(read.reset_preferences().folder_views.is_empty());

        // The gathering follows the same rule, and a saved file without it still reads.
        assert_eq!(cfg.folder_group(Path::new("/f/Fotos")), GroupBy::None);
        cfg.remember_folder_group(Path::new("/f/Fotos"), GroupBy::Kind);
        cfg.remember_folder_group(Path::new("/f/Fotos/2024"), GroupBy::None);
        assert_eq!(cfg.folder_group(Path::new("/f/Fotos/2023/x")), GroupBy::Kind);
        assert_eq!(cfg.folder_group(Path::new("/f/Fotos/2024/raw")), GroupBy::None);
        assert_eq!(cfg.folder_view(Path::new("/f/Fotos")).0, Some(ViewKind::Gallery), "the view stays");
        assert_eq!(parse(&toml::to_string(&cfg).unwrap()).unwrap().folder_group(Path::new("/f/Fotos")), GroupBy::Kind);
    }

    #[test]
    fn a_broken_folder_view_keeps_the_rest() {
        let text = "show_hidden = true\n\n[[folder_views]]\npath = \"/a\"\nview = \"List\"\nsort = \"Size\"\norder = \"Descending\"\n\n[[folder_views]]\npath = \"/b\"\nview = \"Nope\"\nsort = \"Size\"\norder = \"Descending\"\n";
        let cfg = parse(text).unwrap();
        assert!(cfg.show_hidden);
        assert_eq!(cfg.folder_views.iter().map(|v| v.path.as_path()).collect::<Vec<_>>(), [Path::new("/a")]);
        // A part left out (or never chosen) reads as not chosen.
        assert_eq!(parse("[[folder_views]]\npath = \"/c\"\nsort = \"Size\"\n").unwrap().folder_view(Path::new("/c")), (None, Some((SortKey::Size, SortOrder::Ascending))));
        assert!(parse("folder_views = \"x\"\nshow_hidden = true\n").unwrap().show_hidden);
    }

    #[test]
    fn folder_views_keep_the_newest_and_save_only_names_toml_can_write() {
        use std::os::unix::ffi::OsStrExt;
        let mut cfg = Config::default();
        for i in 0..MAX_FOLDER_VIEWS + 2 {
            cfg.remember_folder_view(&PathBuf::from(format!("/d/{i}")), Some(ViewKind::List), None);
        }
        // Choosing again moves a folder to the newest end, without a duplicate.
        cfg.remember_folder_view(Path::new("/d/5"), Some(ViewKind::Icons), None);
        assert_eq!(cfg.folder_views.len(), MAX_FOLDER_VIEWS);
        assert_eq!(cfg.folder_views[0].path, Path::new("/d/2"));
        assert_eq!(cfg.folder_views.last().unwrap().path, Path::new("/d/5"));
        assert_eq!(cfg.folder_views.iter().filter(|v| v.path == Path::new("/d/5")).count(), 1);

        let odd = PathBuf::from(std::ffi::OsStr::from_bytes(b"/d/caf\xe9"));
        cfg.remember_folder_view(&odd, Some(ViewKind::Gallery), None);
        assert_eq!(cfg.folder_view(&odd).0, Some(ViewKind::Gallery), "it lasts while Quack runs");
        let read = parse(&toml::to_string_pretty(&cfg).unwrap()).unwrap();
        assert_eq!(read.folder_views.len(), MAX_FOLDER_VIEWS - 1);
        assert_eq!(read.folder_view(&odd).0, None);
    }

    /// One favorite this build cannot read never costs the rest of the file.
    #[test]
    fn a_broken_favorite_keeps_the_other_settings() {
        let text = "show_hidden = true\n\n[[favorites]]\npath = \"/a/Frieren\"\nname = \"Frieren\"\nicon = \"tvv\"\n\n[[favorites]]\nname = \"sem caminho\"\nicon = \"tv\"\n";
        let cfg = parse(text).unwrap();
        assert!(cfg.show_hidden);
        let favorites = cfg.favorites.unwrap();
        assert_eq!(favorites.len(), 1);
        assert_eq!((favorites[0].name.as_str(), favorites[0].icon), ("Frieren", crate::PlaceIcon::Folder));
        assert_eq!(parse("favorites = \"x\"\nshow_hidden = true\n").unwrap().favorites, None);
    }

    /// A config written before tags had names reads back as the seven
    /// colours with their old keys and bits: files and index stay valid.
    #[test]
    fn an_old_config_gets_the_seven_colours() {
        let cfg = parse("show_hidden = true\nindex_roots = [\"/tmp\"]\n").unwrap();
        assert_eq!(cfg.tags, crate::tags::default_tags());
        let ids: Vec<&str> = cfg.tags.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["red", "orange", "yellow", "green", "blue", "purple", "gray"]);
        assert!(cfg.tags.iter().enumerate().all(|(i, t)| usize::from(t.bit) == i));
        // Every tag deleted stays deleted.
        assert!(parse("tags = []\n").unwrap().tags.is_empty());
    }

    /// A tag entry missing fields, with a bit out of range or not a table
    /// at all costs that entry, never the rest of the config.
    #[test]
    fn a_malformed_tag_entry_keeps_the_rest_of_the_config() {
        let text = r##"text_scale = 120
tags = [
  { id = "red", name = "Vermelho", color = "#c9545f", bit = 0 },
  { id = "t1", name = "Sem bit" },
  { id = "t2", name = "Bit enorme", color = "#123456", bit = 300 },
  { id = "t3", name = "Bit negativo", color = "#123456", bit = -1 },
  "não é tag",
]
"##;
        let cfg = parse(text).expect("the config still reads");
        assert_eq!(cfg.text_scale, 120);
        let summary: Vec<(&str, u8)> = cfg.tags.iter().map(|t| (t.id.as_str(), t.bit)).collect();
        assert_eq!(summary, [("red", 0), ("t1", 1), ("t2", 2), ("t3", 3)]);
        assert_eq!(cfg.tags[1].color, crate::tags::FALLBACK_COLOR);
    }

    #[test]
    fn broken_tags_are_repaired_in_place() {
        let text = r##"
[[tags]]
id = "red"
name = "  Vermelho, forte "
color = "C9545F"
bit = 0

[[tags]]
id = "red"
name = "Repetido"
color = "#000000"
bit = 5

[[tags]]
id = "t1"
name = "Mesmo bit"
color = "nada"
bit = 0

[[tags]]
id = "t2"
name = "   "
color = "#000000"
bit = 3

[[tags]]
id = "t3"
name = "Fora"
color = "#abc"
bit = 63
"##;
        let tags = parse(text).unwrap().tags;
        let summary: Vec<(&str, &str, &str, u8)> =
            tags.iter().map(|t| (t.id.as_str(), t.name.as_str(), t.color.as_str(), t.bit)).collect();
        assert_eq!(
            summary,
            [
                ("red", "Vermelho  forte", "#c9545f", 0),
                ("t1", "Mesmo bit", "#8a8a87", 1),
                ("t3", "Fora", "#aabbcc", 2),
            ]
        );
    }

    #[test]
    fn saving_replaces_the_file_whole_and_leaves_nothing_beside_it() {
        let dir = std::env::temp_dir().join(format!("quack-config-atomic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(&path, format!("show_hidden = false\n{}", "# a long tail the new file must not keep\n".repeat(50))).unwrap();

        save_to(&path, &Config { show_hidden: true, ..Config::default() }).unwrap();

        assert!(load_from(&path).0.show_hidden);
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, vec![std::ffi::OsString::from("config.toml")]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn saving_through_a_link_keeps_the_link() {
        let dir = std::env::temp_dir().join(format!("quack-config-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let real = dir.join("dotfiles.toml");
        std::fs::write(&real, "").unwrap();
        let link = dir.join("config.toml");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        save_to(&link, &Config { show_hidden: true, ..Config::default() }).unwrap();

        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert!(load_from(&real).0.show_hidden);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn dragged_widths_read_back_within_range() {
        let config = parse(
            "sidebar_w = 90\npane_w = 400\n[list_widths]\nSize = 120\nKind = 4000\n",
        )
        .unwrap();
        assert_eq!(config.sidebar_w, Some(160));
        assert_eq!(config.pane_w, Some(400));
        assert_eq!(config.list_widths.get(&ListColumn::Size), Some(&120));
        assert_eq!(config.list_widths.get(&ListColumn::Kind), Some(&480));
        assert_eq!(Config::default().sidebar_w, None);

        let path = std::env::temp_dir().join(format!("quack-config-widths-{}.toml", std::process::id()));
        save_to(&path, &config).unwrap();
        let read = load_from(&path).0;
        assert_eq!(read.list_widths, config.list_widths);
        assert_eq!(read.pane_w, Some(400));
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn item_sizes_step_by_ten_within_range() {
        let config = parse("[item_size]\nicons = 500\nlist = 64\ncolumns = 134\n").unwrap();
        assert_eq!(config.item_size, ItemSizes { list: 70, columns: 130, icons: 200, gallery: 100 });
        let mut sizes = ItemSizes::default();
        sizes.step(ViewKind::Icons, Some(3));
        assert_eq!(sizes.icons, 130);
        sizes.step(ViewKind::Icons, Some(20));
        assert_eq!(sizes.icons, 200);
        sizes.step(ViewKind::List, Some(-9));
        assert_eq!(sizes.list, 70);
        sizes.step(ViewKind::Icons, None);
        assert_eq!(sizes.get(ViewKind::Icons), 100);
        assert_eq!(sizes.get(ViewKind::Gallery), 100);
    }

    #[test]
    fn an_old_light_config_keeps_its_theme() {
        let config = parse("show_hidden = true\ndark = false\n").unwrap();
        assert_eq!(config.theme, ThemeChoice::Light);
        assert!(config.show_hidden);
        assert_eq!(config.list_columns, vec![ListColumn::Size, ListColumn::Kind, ListColumn::Modified]);
        let config = parse("dark = false\ntheme = \"System\"\n").unwrap();
        assert_eq!(config.theme, ThemeChoice::System);
    }

    #[test]
    fn out_of_range_values_come_back_in() {
        let config = parse(
            "text_scale = 400\nui_scale = 137\ncolumns_on_screen = 9\ncolumn_min_w = 10\nlist_columns = [\"Size\", \"Size\", \"Tags\"]\n",
        )
        .unwrap();
        assert_eq!(config.text_scale, 150);
        assert_eq!(config.ui_scale, 100);
        assert_eq!(config.columns_on_screen, 4);
        assert_eq!(config.column_min_w, 160);
        assert_eq!(config.list_columns, vec![ListColumn::Size, ListColumn::Tags]);
    }

    #[test]
    fn resetting_keeps_the_indexed_folders() {
        let custom = vec![TagDef { id: "t1".into(), name: "Só uma".into(), color: "#123456".into(), bit: 0 }];
        assert_eq!(Config { tags: custom.clone(), ..Config::default() }.reset_preferences().tags, custom);
        let config =
            Config { text_scale: 140, index_roots: vec![PathBuf::from("/data")], ..Config::default() };
        let reset = config.reset_preferences();
        assert_eq!(reset.text_scale, 100);
        assert_eq!(reset.index_roots, vec![PathBuf::from("/data")]);
    }

    fn config_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("quack-config-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    #[test]
    fn a_missing_config_is_the_default_and_no_mistake() {
        let dir = config_dir("missing");
        assert_eq!(load_from(&dir.join("config.toml")), (Config::default(), None));
        assert!(names_in(&dir).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// One wrong value used to read as an empty config, which the next change
    /// in Settings then wrote over the user's favorites and preferences.
    #[test]
    fn a_wrong_value_costs_only_itself_and_the_file_is_kept() {
        let dir = config_dir("wrong-value");
        let path = dir.join("config.toml");
        let text = "text_scale = \"abc\"\nshow_hidden = true\ntheme = \"Light\"\n\n[item_size]\nicons = 150\n\n[[favorites]]\npath = \"/a/Work\"\nname = \"Work\"\nicon = \"folder\"\n";
        std::fs::write(&path, text).unwrap();

        let (mut config, mistakes) = load_from(&path);
        let copy = dir.join("config.broken.toml");
        assert_eq!(mistakes, Some(ConfigMistakes { settings: vec!["text_scale".into()], copy: Some(copy.clone()) }));
        assert_eq!((config.text_scale, config.show_hidden, config.theme, config.item_size.icons), (100, true, ThemeChoice::Light, 150));
        assert_eq!(config.favorites.as_ref().unwrap()[0].name, "Work");
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), text);

        config.show_hidden = false;
        save_to(&path, &config).unwrap();
        assert_eq!(load_from(&path), (config, None), "the file saved has no mistake left");
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), text);
        assert_eq!(names_in(&dir), ["config.broken.toml", "config.toml"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_value_no_type_can_hold_costs_only_itself() {
        let dir = config_dir("impossible");
        let path = dir.join("config.toml");
        for bad in ["1.2.3", "1e999", "0x", "99999999999999999999", "2026-13-45"] {
            let text = format!(
                "show_hidden = true\ntext_scale = {bad}\nservers = [\"sftp://nas/\", {bad}]\n\n[item_size]\nicons = 150\nlist = {bad}\n\n[[favorites]]\npath = \"/a/Work\"\nname = {bad}\n\n[[favorites]]\npath = \"/a/Photos\"\nname = \"Photos\"\nicon = \"Folder\"\n"
            );
            std::fs::write(&path, &text).unwrap();
            let (config, mistakes) = load_from(&path);
            let mistakes = mistakes.unwrap();
            assert_eq!(mistakes.settings, ["favorites", "item_size", "servers", "text_scale"], "{bad}");
            assert_eq!(std::fs::read_to_string(mistakes.copy.unwrap()).unwrap(), text);
            assert_eq!((config.show_hidden, config.text_scale, config.item_size.icons, config.item_size.list), (true, 100, 150, 100), "{bad}");
            assert_eq!(config.servers.len(), 1, "{bad}");
            let names: Vec<&str> = config.favorites.as_ref().unwrap().iter().map(|f| f.name.as_str()).collect();
            assert_eq!(names, ["Work", "Photos"], "{bad}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn shortcuts_saved_under_portuguese_names_still_count() {
        let config = parse("[keybindings]\nBuscar = \"Ctrl+Shift+F\"\n\"Nova aba\" = \"Ctrl+Y\"\n\"New tab\" = \"Ctrl+U\"\n\"Quick Look\" = \"F3\"\n").unwrap();
        let chords: Vec<(&str, &str)> = config.keybindings.iter().map(|(id, chord)| (id.as_str(), chord.as_str())).collect();
        assert_eq!(chords, [("New tab", "Ctrl+U"), ("Quick Look", "F3"), ("Search", "Ctrl+Shift+F")]);
    }

    #[test]
    fn a_syntax_mistake_keeps_the_lines_that_read() {
        let dir = config_dir("syntax");
        let path = dir.join("config.toml");
        for text in ["show_hidden = true\ntheme = \"Light\nfolders_first = false\n", "show_hidden = true\ntext_scale =\nfolders_first = false\n", "show_hidden = true\n[[[\n"] {
            std::fs::write(&path, text).unwrap();
            let (config, mistakes) = load_from(&path);
            assert!(config.show_hidden, "{text}");
            assert_eq!(std::fs::read_to_string(mistakes.unwrap().copy.unwrap()).unwrap(), text);
        }
        // Not one line of it is a config: the defaults, and the file kept.
        std::fs::write(&path, b"\xff\xfe{{{").unwrap();
        let (config, mistakes) = load_from(&path);
        assert_eq!(config, Config::default());
        assert_eq!(std::fs::read(mistakes.unwrap().copy.unwrap()).unwrap(), b"\xff\xfe{{{");
        assert_eq!(names_in(&dir).len(), 5, "each file its own copy");
        load_from(&path);
        assert_eq!(names_in(&dir).len(), 5, "the same file is not copied again");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_entry_left_out_of_a_list_counts_as_a_mistake() {
        let dir = config_dir("entry");
        let path = dir.join("config.toml");
        std::fs::write(&path, "[[actions]]\nname = \"Shrink\"\ncommand = \"magick %f %n.jpg\"\nkinds = \"pictures\"\n").unwrap();
        let (config, mistakes) = load_from(&path);
        assert!(config.actions.is_empty());
        let mistakes = mistakes.unwrap();
        assert_eq!(mistakes.settings, ["actions"]);
        assert_eq!(mistakes.notice(), "Settings with mistakes: actions. The original is kept as config.broken.toml");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The file changed by hand while Quack runs gets the same care.
    #[test]
    fn saving_over_a_broken_file_keeps_it_or_leaves_it_alone() {
        use std::os::unix::fs::PermissionsExt;
        let dir = config_dir("save-over");
        let path = dir.join("config.toml");
        std::fs::write(&path, "show_hidden = maybe\n").unwrap();
        save_to(&path, &Config::default()).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("config.broken.toml")).unwrap(), "show_hidden = maybe\n");

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root reads it all the same.
        if std::fs::read(&path).is_err() {
            let (unread, mistakes) = load_from(&path);
            assert_eq!(mistakes, Some(ConfigMistakes { settings: Vec::new(), copy: None }));
            assert!(save_to(&path, &Config { show_hidden: true, ..Config::default() }).is_err());
            // Back within reach while Quack is open: still not its to write over.
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            assert!(save_to(&path, &Config { show_hidden: true, ..unread.reset_preferences() }).is_err());
            assert!(!load_from(&path).0.show_hidden, "left alone");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn index_exclude_roundtrips_and_survives_reset() {
        let dir = std::env::temp_dir().join(format!("quack-config-ex-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("config.toml");
        let cfg = Config {
            index_exclude: vec![
                "dist".into(),
                " ~/Projetos/pesados/ ".into(),
                "dist".into(),
                "  ".into(),
            ],
            ..Config::default()
        };
        save_to(&file, &cfg).unwrap();
        let read = load_from(&file).0;
        assert_eq!(read.index_exclude, vec!["dist", "~/Projetos/pesados"]);
        assert_eq!(read.reset_preferences().index_exclude, read.index_exclude);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_copies_roundtrips_and_resets_to_false() {
        let cfg = Config { verify_copies: true, ..Config::default() };
        let parsed = parse(&toml::to_string_pretty(&cfg).unwrap()).unwrap();
        assert!(parsed.verify_copies);
        assert!(!parsed.reset_preferences().verify_copies);
    }

    #[test]
    fn non_utf8_paths_in_roots_and_last_dirs_do_not_break_save() {
        use std::os::unix::ffi::OsStrExt;
        let odd = PathBuf::from(std::ffi::OsStr::from_bytes(b"/tmp/caf\xff"));
        let cfg = Config {
            index_roots: vec![PathBuf::from("/tmp/ok"), odd.clone()],
            last_dirs: vec![odd, PathBuf::from("/tmp/last")],
            ..Config::default()
        };
        let text = toml::to_string_pretty(&cfg).unwrap();
        let parsed = parse(&text).unwrap();
        assert_eq!(parsed.index_roots, vec![PathBuf::from("/tmp/ok")]);
        assert_eq!(parsed.last_dirs, vec![PathBuf::from("/tmp/last")]);
    }

    #[test]
    fn saved_searches_roundtrip_in_toml() {
        let cfg = Config {
            saved_searches: vec![SavedSearch {
                name: "PDFs recentes".into(),
                query: "ext:pdf date:7d".into(),
                content: false,
            }],
            ..Config::default()
        };
        let parsed = parse(&toml::to_string_pretty(&cfg).unwrap()).unwrap();
        assert_eq!(parsed.saved_searches, cfg.saved_searches);
    }
}
