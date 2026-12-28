//! The user's tags as the widgets draw them: set once by the app whenever
//! the config changes, read while drawing (like the date clock), so a dot
//! deep inside a row needs no extra argument.

use std::sync::Arc;

use egui::Color32;
use qk_core::TagDef;

#[derive(Default)]
pub struct TagSet {
    defs: Vec<TagDef>,
    colors: Vec<Color32>,
}

impl TagSet {
    pub fn new(defs: &[TagDef]) -> Self {
        let colors = defs.iter().map(color_of).collect();
        Self { defs: defs.to_vec(), colors }
    }

    /// Every tag, in the order the user gave them.
    pub fn iter(&self) -> impl Iterator<Item = (&TagDef, Color32)> {
        self.defs.iter().zip(self.colors.iter().copied())
    }

    pub fn get(&self, id: &str) -> Option<(&TagDef, Color32)> {
        self.iter().find(|(def, _)| def.id == id)
    }

    pub fn is_empty(&self) -> bool {
        self.defs.is_empty()
    }

    pub fn len(&self) -> usize {
        self.defs.len()
    }

    /// The colours of the ids a file carries that a tag still defines, in
    /// the file's order.
    pub fn colors_of<'a>(&'a self, ids: &'a [String]) -> impl Iterator<Item = Color32> + 'a {
        ids.iter().filter_map(|id| self.get(id).map(|(_, color)| color))
    }
}

/// The tag's colour; a broken hex draws grey rather than nothing.
pub fn color_of(def: &TagDef) -> Color32 {
    crate::color::parse_hex(&def.color)
        .or_else(|| crate::color::parse_hex(qk_core::tags::FALLBACK_COLOR))
        .unwrap_or(Color32::GRAY)
}

fn key() -> egui::Id {
    egui::Id::unique("quack-tag-set")
}

pub fn set(ctx: &egui::Context, defs: &[TagDef]) {
    ctx.data_mut(|data| data.insert_temp(key(), Arc::new(TagSet::new(defs))));
}

pub fn get(ctx: &egui::Context) -> Arc<TagSet> {
    ctx.data(|data| data.get_temp::<Arc<TagSet>>(key())).unwrap_or_default()
}
