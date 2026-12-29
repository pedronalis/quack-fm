//! Domain model for Quack: no GUI, no global state, testable in isolation.

#[macro_use]
pub mod lang;

pub mod actions;
pub mod apps;
pub mod batch_rename;
pub mod compare;
pub mod config;
pub mod date_labels;
pub mod digest;
pub mod dirsize;
pub mod disks;
pub mod dupes;
pub mod entry;
pub mod exec;
pub mod favorites;
pub mod format;
pub mod fsutil;
pub mod group;
pub mod history;
pub mod keybindings;
pub mod launch;
pub mod listing;
pub mod log;
pub mod mime;
pub mod naming;
pub mod network;
pub mod ops;
pub mod paths;
pub mod phone;
pub mod picker;
pub mod perms;
pub mod procutil;
pub mod recent;
pub mod release;
pub mod places;
pub mod session;
pub mod sizetree;
pub mod sort;
pub mod tags;
pub mod trash;

pub use config::{
    Config, ConfigMistakes, DateStyle, Density, FirstColumn, FolderSize, FolderView, ItemSizes, ListColumn, ShortcutPreset, ThemeChoice, ViewKind,
};
pub use dirsize::{dir_size, DirSize};
pub use sizetree::{read_level, LevelRead, SizeTree};
pub use favorites::Favorite;
pub use entry::{name_starts_with, natural_cmp, Entry, EntryKind, MediaInfo, CHILD_COUNT_CAP};
pub use format::{
    archive_kind, format_count, format_datetime, format_relative, format_size, is_archive, ArchiveKind, Compression, is_audio, is_lossless_audio, kind_label,
};
pub use history::History;
pub use lang::Language;
pub use listing::{read_directory, read_directory_with, Listing, ReadOptions};
pub use ops::{
    apply_undo, conflicts_for, execute, ConflictPolicy, Conflict, OpFailure, OpOutcome, OpProgress,
    OpRequest, UndoAction,
};
pub use paths::{build_gnome_copied_files, build_uri_list, expand, parse_gnome_copied_files, parse_uri_list};
pub use places::{
    free_space, home, parse_mounts, parse_user_dirs, places_for_sidebar, trash_dir, Place, PlaceIcon,
    SpaceInfo,
};
pub use sort::{sort_entries, SortKey, SortOrder};
pub use tags::{TagBits, TagDef};
pub use trash::{list_trash, restore, trash_one, TrashDirs, TrashEntry};

pub mod archives;
pub mod highlight;
pub mod search_query;
mod archives_seven;
