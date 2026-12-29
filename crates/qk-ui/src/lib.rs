//! Quack UI: everything that touches egui. No blocking IO in this crate.

#[macro_use]
extern crate qk_core;

pub mod app_picker;
pub mod art;
pub mod batch_rename;
pub mod archive_view;
pub mod chrome;
pub mod color;
pub mod columns;
pub mod action_list;
pub mod compare_view;
pub mod dupes_view;
pub mod deco;
pub mod disk_dialogs;
pub mod dnd;
pub mod fav_editor;
pub mod favorite_set;
pub mod follow;
pub mod git_badges;
pub mod grip;
pub mod icons;
pub mod markdown_view;
pub mod marquee;
pub mod menu;
pub mod ops_ui;
pub mod palette_modal;
pub mod preview;
pub mod preview_cache;
pub mod quicklook;
pub mod rename;
pub mod path_box;
pub mod picker_bar;
pub mod search_results;
mod sections;
pub mod select_pattern;
pub mod settings;
pub mod sidebar;
pub mod status_bar;
pub mod tag_editor;
mod tag_list;
pub mod tag_set;
pub mod views;
pub mod tabs;
pub mod thumbs;
pub mod theme;
pub mod trash_view;

pub use chrome::{ChromeAction, ChromeState, ViewMode, resize_borders, top_bar, window_outline};
pub use columns::{Column, ColumnLoad, ColumnsAction, ColumnsFit, ColumnsOptions, ColumnsState};
pub use menu::{MenuAction, MenuContext};
pub use ops_ui::{ConflictDecision, ConflictDialogView, ProgressView, ToastAction};
pub use preview::{Integrity, PaneAction, PaneLook, PaneTab};
pub use preview_cache::{
    ArchiveEntry, ArchiveTree, AudioFacts, FileFacts, MarkdownDoc, MdBlock, MdSpan, Preview, PreviewBody, PreviewCache,
    TorrentInfo,
};
pub use path_box::{PathAction, PathBox, Suggestion};
pub use quicklook::{QuickLookAction, QuickLookState};
pub use rename::{EditOutcome, InlineEdit};
pub use search_results::SearchAction;
pub use settings::{IndexRoot, Section, SettingsAction, SettingsView};
pub use sidebar::{DiskView, SidebarAction, SidebarState, SidebarView};
pub use status_bar::{IndexState, StatusInfo};
pub use tabs::{TabAction, TabInfo};
pub use theme::Palette;
pub use thumbs::ThumbCache;

pub mod network_prompt;
