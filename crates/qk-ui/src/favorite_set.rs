//! Which folders are favorites, set by the app whenever the list changes and
//! read while drawing a folder's menu (like the tag set).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use qk_core::Favorite;

fn key() -> egui::Id {
    egui::Id::unique("quack-favorite-set")
}

pub fn set(ctx: &egui::Context, list: &[Favorite]) {
    let paths: Vec<PathBuf> = list.iter().map(|f| f.path.clone()).collect();
    ctx.data_mut(|data| data.insert_temp(key(), Arc::new(paths)));
}

pub fn contains(ctx: &egui::Context, path: &Path) -> bool {
    ctx.data(|data| data.get_temp::<Arc<Vec<PathBuf>>>(key())).is_some_and(|paths| paths.iter().any(|p| p == path))
}
